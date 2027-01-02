#include "openssl_bridge.h"

#include <limits.h>
#include <stdio.h>
#include <string.h>

#include <openssl/asn1.h>
#include <openssl/bio.h>
#include <openssl/bn.h>
#include <openssl/crypto.h>
#include <openssl/err.h>
#include <openssl/evp.h>
#include <openssl/objects.h>
#include <openssl/pem.h>
#include <openssl/rand.h>
#include <openssl/x509.h>
#include <openssl/x509v3.h>

struct strim_pki_key {
    EVP_PKEY *pkey;
};

struct strim_pki_cert {
    X509 *x509;
};

struct cert_spec {
    const char *common_name;
    int validity_days;
    int is_ca;
    int eku;
    const char *const *dns_names;
    size_t dns_name_count;
};

static void clear_error_buffer(char *error, size_t error_size)
{
    if (error && error_size > 0)
        error[0] = '\0';
}

static void set_error(char *error, size_t error_size, const char *message)
{
    if (error && error_size > 0) {
        snprintf(error, error_size, "%s", message);
        error[error_size - 1] = '\0';
    }
}

static void set_openssl_error(char *error, size_t error_size,
                              const char *prefix)
{
    unsigned long code = ERR_get_error();

    if (error && error_size > 0) {
        if (code != 0) {
            char detail[256];
            ERR_error_string_n(code, detail, sizeof(detail));
            snprintf(error, error_size, "%s: %s", prefix, detail);
            error[error_size - 1] = '\0';
        } else {
            snprintf(error, error_size, "%s", prefix);
            error[error_size - 1] = '\0';
        }
    }
    ERR_clear_error();
}

static int reject_password_cb(char *buf, int size, int rwflag, void *user_data)
{
    (void)buf;
    (void)size;
    (void)rwflag;
    (void)user_data;
    return 0;
}

static int validate_common_name(const char *common_name, char *error,
                                size_t error_size)
{
    size_t length;
    const unsigned char *cursor;

    if (!common_name || common_name[0] == '\0') {
        set_error(error, error_size, "common name must not be empty");
        return -1;
    }
    length = strlen(common_name);
    if (length > 64) {
        set_error(error, error_size, "common name is too long");
        return -1;
    }
    cursor = (const unsigned char *)common_name;
    while (*cursor != '\0') {
        if (*cursor < 0x20 || *cursor == 0x7f) {
            set_error(error, error_size,
                      "common name contains control characters");
            return -1;
        }
        cursor++;
    }
    return 0;
}

static int validate_validity_days(int validity_days, char *error,
                                  size_t error_size)
{
    if (validity_days < 1 || validity_days > 36500) {
        set_error(error, error_size,
                  "validity_days must be between 1 and 36500");
        return -1;
    }
    return 0;
}

static int validate_dns_name(const char *name, char *error,
                             size_t error_size)
{
    size_t length;
    const unsigned char *cursor;

    if (!name || name[0] == '\0') {
        set_error(error, error_size, "DNS name must not be empty");
        return -1;
    }
    length = strlen(name);
    if (length > 253) {
        set_error(error, error_size, "DNS name is too long");
        return -1;
    }
    cursor = (const unsigned char *)name;
    while (*cursor != '\0') {
        if (*cursor <= 0x20 || *cursor >= 0x7f) {
            set_error(error, error_size, "DNS name contains invalid characters");
            return -1;
        }
        cursor++;
    }
    return 0;
}

static EVP_PKEY *generate_p256_key(char *error, size_t error_size)
{
    EVP_PKEY_CTX *ctx = NULL;
    EVP_PKEY *pkey = NULL;

    ctx = EVP_PKEY_CTX_new_from_name(NULL, "EC", NULL);
    if (!ctx) {
        set_openssl_error(error, error_size,
                          "failed to create key generation context");
        return NULL;
    }
    if (EVP_PKEY_keygen_init(ctx) <= 0 ||
        EVP_PKEY_CTX_set_group_name(ctx, "P-256") <= 0 ||
        EVP_PKEY_generate(ctx, &pkey) <= 0) {
        set_openssl_error(error, error_size, "failed to generate P-256 key");
        EVP_PKEY_CTX_free(ctx);
        if (pkey)
            EVP_PKEY_free(pkey);
        return NULL;
    }
    EVP_PKEY_CTX_free(ctx);
    return pkey;
}

static int set_random_serial(X509 *cert, char *error, size_t error_size)
{
    unsigned char bytes[16];
    BIGNUM *bn = NULL;
    ASN1_INTEGER *serial = NULL;
    int rc = -1;

    if (RAND_bytes(bytes, (int)sizeof(bytes)) != 1) {
        set_openssl_error(error, error_size,
                          "failed to generate certificate serial number");
        return -1;
    }
    bytes[0] &= 0x7f;
    bytes[sizeof(bytes) - 1] |= 0x01;
    bn = BN_bin2bn(bytes, (int)sizeof(bytes), NULL);
    if (!bn) {
        set_openssl_error(error, error_size,
                          "failed to encode certificate serial number");
        goto out;
    }
    serial = BN_to_ASN1_INTEGER(bn, NULL);
    if (!serial) {
        set_openssl_error(error, error_size,
                          "failed to encode certificate serial number");
        goto out;
    }
    if (X509_set_serialNumber(cert, serial) != 1) {
        set_openssl_error(error, error_size,
                          "failed to set certificate serial number");
        goto out;
    }
    rc = 0;
out:
    ASN1_INTEGER_free(serial);
    BN_free(bn);
    return rc;
}

static int add_extension(X509 *cert, X509 *issuer, int nid, const char *value,
                         char *error, size_t error_size)
{
    X509V3_CTX ctx;
    X509_EXTENSION *extension;

    X509V3_set_ctx(&ctx, issuer, cert, NULL, NULL, 0);
    extension = X509V3_EXT_conf_nid(NULL, &ctx, nid, value);
    if (!extension) {
        set_openssl_error(error, error_size,
                          "failed to build certificate extension");
        return -1;
    }
    if (X509_add_ext(cert, extension, -1) != 1) {
        set_openssl_error(error, error_size,
                          "failed to add certificate extension");
        X509_EXTENSION_free(extension);
        return -1;
    }
    X509_EXTENSION_free(extension);
    return 0;
}

static int add_dns_sans(X509 *cert, const char *const *dns_names, size_t count,
                        char *error, size_t error_size)
{
    STACK_OF(GENERAL_NAME) *names = NULL;
    size_t i;
    int rc = -1;

    names = sk_GENERAL_NAME_new_null();
    if (!names) {
        set_openssl_error(error, error_size,
                          "failed to allocate DNS subject alternative names");
        return -1;
    }
    for (i = 0; i < count; i++) {
        GENERAL_NAME *name = GENERAL_NAME_new();
        ASN1_IA5STRING *dns = ASN1_IA5STRING_new();

        if (!name || !dns) {
            GENERAL_NAME_free(name);
            ASN1_IA5STRING_free(dns);
            set_error(error, error_size,
                      "failed to allocate DNS subject alternative name");
            goto out;
        }
        if (ASN1_STRING_set(dns, dns_names[i],
                            (int)strlen(dns_names[i])) != 1) {
            GENERAL_NAME_free(name);
            ASN1_IA5STRING_free(dns);
            set_openssl_error(error, error_size,
                              "failed to set DNS subject alternative name");
            goto out;
        }
        GENERAL_NAME_set0_value(name, GEN_DNS, dns);
        if (sk_GENERAL_NAME_push(names, name) <= 0) {
            GENERAL_NAME_free(name);
            set_error(error, error_size,
                      "failed to append DNS subject alternative name");
            goto out;
        }
    }
    if (X509_add1_ext_i2d(cert, NID_subject_alt_name, names, 0,
                          X509V3_ADD_DEFAULT) != 1) {
        set_openssl_error(error, error_size,
                          "failed to add subject alternative name extension");
        goto out;
    }
    rc = 0;
out:
    sk_GENERAL_NAME_pop_free(names, GENERAL_NAME_free);
    return rc;
}

static X509 *build_certificate(X509 *issuer_cert, EVP_PKEY *issuer_key,
                               EVP_PKEY *subject_key,
                               const struct cert_spec *spec, char *error,
                               size_t error_size)
{
    X509 *cert = NULL;
    X509_NAME *subject_name = NULL;
    const char *eku_value;

    cert = X509_new();
    if (!cert) {
        set_openssl_error(error, error_size,
                          "failed to allocate certificate");
        return NULL;
    }
    if (X509_set_version(cert, 2) != 1) {
        set_openssl_error(error, error_size,
                          "failed to set certificate version");
        goto out;
    }
    if (set_random_serial(cert, error, error_size) != 0)
        goto out;
    if (X509_gmtime_adj(X509_getm_notBefore(cert), 0) == NULL ||
        X509_gmtime_adj(X509_getm_notAfter(cert),
                        (long)spec->validity_days * 86400L) == NULL) {
        set_openssl_error(error, error_size,
                          "failed to set certificate validity period");
        goto out;
    }
    subject_name = X509_NAME_new();
    if (!subject_name) {
        set_openssl_error(error, error_size,
                          "failed to allocate certificate subject");
        goto out;
    }
    if (X509_NAME_add_entry_by_txt(subject_name, "CN", MBSTRING_UTF8,
                                   (const unsigned char *)spec->common_name,
                                   (int)strlen(spec->common_name), -1,
                                   0) != 1) {
        set_openssl_error(error, error_size,
                          "failed to set certificate common name");
        goto out;
    }
    if (X509_set_subject_name(cert, subject_name) != 1) {
        set_openssl_error(error, error_size,
                          "failed to set certificate subject name");
        goto out;
    }
    if (spec->is_ca) {
        if (X509_set_issuer_name(cert, subject_name) != 1) {
            set_openssl_error(error, error_size,
                              "failed to set certificate issuer name");
            goto out;
        }
    } else {
        if (X509_set_issuer_name(cert,
                                 X509_get_subject_name(issuer_cert)) != 1) {
            set_openssl_error(error, error_size,
                              "failed to set certificate issuer name");
            goto out;
        }
    }
    if (X509_set_pubkey(cert, subject_key) != 1) {
        set_openssl_error(error, error_size,
                          "failed to set certificate public key");
        goto out;
    }
    if (spec->is_ca) {
        if (add_extension(cert, cert, NID_basic_constraints,
                          "critical,CA:TRUE", error, error_size) != 0 ||
            add_extension(cert, cert, NID_key_usage,
                          "critical,keyCertSign,cRLSign", error,
                          error_size) != 0 ||
            add_extension(cert, cert, NID_subject_key_identifier, "hash",
                          error, error_size) != 0 ||
            add_extension(cert, cert, NID_authority_key_identifier,
                          "keyid:always", error, error_size) != 0)
            goto out;
    } else {
        if (add_extension(cert, issuer_cert, NID_basic_constraints,
                          "critical,CA:FALSE", error, error_size) != 0 ||
            add_extension(cert, issuer_cert, NID_key_usage,
                          "critical,digitalSignature", error,
                          error_size) != 0 ||
            add_extension(cert, issuer_cert, NID_subject_key_identifier,
                          "hash", error, error_size) != 0 ||
            add_extension(cert, issuer_cert, NID_authority_key_identifier,
                          "keyid:always", error, error_size) != 0)
            goto out;
        if (spec->eku == STRIM_PKI_EKU_SERVER_AUTH)
            eku_value = "serverAuth";
        else if (spec->eku == STRIM_PKI_EKU_CLIENT_AUTH)
            eku_value = "clientAuth";
        else {
            set_error(error, error_size,
                      "invalid extended key usage for certificate");
            goto out;
        }
        if (add_extension(cert, issuer_cert, NID_ext_key_usage, eku_value,
                          error, error_size) != 0)
            goto out;
        if (spec->eku == STRIM_PKI_EKU_SERVER_AUTH &&
            add_dns_sans(cert, spec->dns_names, spec->dns_name_count, error,
                         error_size) != 0)
            goto out;
    }
    if (X509_sign(cert, issuer_key, EVP_sha256()) <= 0) {
        set_openssl_error(error, error_size, "failed to sign certificate");
        goto out;
    }
    X509_NAME_free(subject_name);
    return cert;
out:
    X509_NAME_free(subject_name);
    X509_free(cert);
    return NULL;
}

static struct strim_pki_key *wrap_key(EVP_PKEY *pkey, char *error,
                                      size_t error_size)
{
    struct strim_pki_key *key = OPENSSL_zalloc(sizeof(*key));

    if (!key) {
        set_error(error, error_size, "memory allocation failed");
        return NULL;
    }
    key->pkey = pkey;
    return key;
}

static struct strim_pki_cert *wrap_cert(X509 *x509, char *error,
                                        size_t error_size)
{
    struct strim_pki_cert *cert = OPENSSL_zalloc(sizeof(*cert));

    if (!cert) {
        set_error(error, error_size, "memory allocation failed");
        return NULL;
    }
    cert->x509 = x509;
    return cert;
}

static int bio_to_buffer(BIO *bio, char **out_pem, size_t *out_len,
                         char *error, size_t error_size)
{
    char *data = NULL;
    long length;
    char *buffer;

    length = BIO_get_mem_data(bio, &data);
    if (length <= 0 || !data) {
        set_openssl_error(error, error_size, "failed to encode PEM data");
        return -1;
    }
    buffer = OPENSSL_malloc((size_t)length + 1);
    if (!buffer) {
        set_error(error, error_size, "memory allocation failed");
        return -1;
    }
    memcpy(buffer, data, (size_t)length);
    buffer[length] = '\0';
    *out_pem = buffer;
    *out_len = (size_t)length;
    return 0;
}

static int issue_certificate(const struct strim_pki_cert *ca_cert,
                             const struct strim_pki_key *ca_key,
                             const char *common_name,
                             const char *const *dns_names,
                             size_t dns_name_count, int validity_days, int eku,
                             struct strim_pki_key **out_key,
                             struct strim_pki_cert **out_cert, char *error,
                             size_t error_size)
{
    struct cert_spec spec;
    EVP_PKEY *pkey = NULL;
    X509 *x509 = NULL;
    struct strim_pki_key *key = NULL;
    struct strim_pki_cert *cert = NULL;
    size_t i;

    clear_error_buffer(error, error_size);
    if (out_key)
        *out_key = NULL;
    if (out_cert)
        *out_cert = NULL;
    if (!out_key || !out_cert) {
        set_error(error, error_size, "output pointers must not be null");
        return -1;
    }
    if (!ca_cert || !ca_cert->x509 || !ca_key || !ca_key->pkey) {
        set_error(error, error_size, "CA certificate and key are required");
        return -1;
    }
    if (validate_common_name(common_name, error, error_size) != 0 ||
        validate_validity_days(validity_days, error, error_size) != 0)
        return -1;
    if (X509_check_private_key(ca_cert->x509, ca_key->pkey) != 1) {
        set_openssl_error(error, error_size,
                          "CA private key does not match CA certificate");
        return -1;
    }
    if (X509_check_ca(ca_cert->x509) <= 0) {
        set_error(error, error_size,
                  "issuer certificate is not a CA certificate");
        return -1;
    }
    if (eku == STRIM_PKI_EKU_SERVER_AUTH) {
        if (!dns_names || dns_name_count == 0) {
            set_error(error, error_size,
                      "server certificate requires at least one DNS name");
            return -1;
        }
        for (i = 0; i < dns_name_count; i++) {
            if (validate_dns_name(dns_names[i], error, error_size) != 0)
                return -1;
        }
    } else if (eku != STRIM_PKI_EKU_CLIENT_AUTH) {
        set_error(error, error_size, "invalid extended key usage");
        return -1;
    }
    pkey = generate_p256_key(error, error_size);
    if (!pkey)
        return -1;
    spec.common_name = common_name;
    spec.validity_days = validity_days;
    spec.is_ca = 0;
    spec.eku = eku;
    spec.dns_names = dns_names;
    spec.dns_name_count = dns_name_count;
    x509 = build_certificate(ca_cert->x509, ca_key->pkey, pkey, &spec, error,
                             error_size);
    if (!x509) {
        EVP_PKEY_free(pkey);
        return -1;
    }
    key = wrap_key(pkey, error, error_size);
    if (!key) {
        EVP_PKEY_free(pkey);
        X509_free(x509);
        return -1;
    }
    cert = wrap_cert(x509, error, error_size);
    if (!cert) {
        strim_pki_key_free(key);
        X509_free(x509);
        return -1;
    }
    *out_key = key;
    *out_cert = cert;
    return 0;
}

int strim_pki_generate_key(struct strim_pki_key **out, char *error,
                           size_t error_size)
{
    EVP_PKEY *pkey;
    struct strim_pki_key *key;

    clear_error_buffer(error, error_size);
    if (out)
        *out = NULL;
    if (!out) {
        set_error(error, error_size, "out pointer must not be null");
        return -1;
    }
    pkey = generate_p256_key(error, error_size);
    if (!pkey)
        return -1;
    key = wrap_key(pkey, error, error_size);
    if (!key) {
        EVP_PKEY_free(pkey);
        return -1;
    }
    *out = key;
    return 0;
}

void strim_pki_key_free(struct strim_pki_key *key)
{
    if (!key)
        return;
    EVP_PKEY_free(key->pkey);
    OPENSSL_clear_free(key, sizeof(*key));
}

int strim_pki_key_to_pem(const struct strim_pki_key *key, char **out_pem,
                         size_t *out_len, char *error, size_t error_size)
{
    BIO *bio = NULL;
    int rc = -1;

    clear_error_buffer(error, error_size);
    if (out_pem)
        *out_pem = NULL;
    if (out_len)
        *out_len = 0;
    if (!key || !key->pkey || !out_pem || !out_len) {
        set_error(error, error_size, "invalid arguments");
        return -1;
    }
    bio = BIO_new(BIO_s_mem());
    if (!bio) {
        set_openssl_error(error, error_size, "failed to allocate PEM buffer");
        return -1;
    }
    if (PEM_write_bio_PrivateKey(bio, key->pkey, NULL, NULL, 0, NULL,
                                 NULL) != 1) {
        set_openssl_error(error, error_size,
                          "failed to encode private key PEM");
        goto out;
    }
    if (bio_to_buffer(bio, out_pem, out_len, error, error_size) != 0)
        goto out;
    rc = 0;
out:
    BIO_free(bio);
    return rc;
}

int strim_pki_key_from_pem(const char *pem, size_t pem_len,
                           struct strim_pki_key **out, char *error,
                           size_t error_size)
{
    BIO *bio = NULL;
    EVP_PKEY *pkey = NULL;
    struct strim_pki_key *key = NULL;
    char group[64];
    size_t group_len = 0;
    int rc = -1;

    clear_error_buffer(error, error_size);
    if (out)
        *out = NULL;
    if (!pem || pem_len == 0 || !out) {
        set_error(error, error_size, "PEM data is required");
        return -1;
    }
    if (pem_len > (size_t)INT_MAX) {
        set_error(error, error_size, "PEM data is too large");
        return -1;
    }
    bio = BIO_new_mem_buf(pem, (int)pem_len);
    if (!bio) {
        set_openssl_error(error, error_size,
                          "failed to allocate PEM input buffer");
        return -1;
    }
    pkey = PEM_read_bio_PrivateKey(bio, NULL, reject_password_cb, NULL);
    if (!pkey) {
        set_openssl_error(error, error_size,
                          "failed to parse private key PEM");
        goto out;
    }
    if (EVP_PKEY_is_a(pkey, "EC") != 1) {
        set_error(error, error_size, "private key is not an EC key");
        goto out;
    }
    if (EVP_PKEY_get_group_name(pkey, group, sizeof(group), &group_len) != 1 ||
        (strcmp(group, "P-256") != 0 &&
         strcmp(group, "prime256v1") != 0)) {
        set_error(error, error_size, "private key is not a P-256 key");
        goto out;
    }
    key = wrap_key(pkey, error, error_size);
    if (!key)
        goto out;
    pkey = NULL;
    *out = key;
    rc = 0;
out:
    EVP_PKEY_free(pkey);
    BIO_free(bio);
    if (rc != 0)
        ERR_clear_error();
    return rc;
}

void strim_pki_pem_free(char *pem, size_t pem_len)
{
    if (!pem)
        return;
    if (pem_len > 0)
        OPENSSL_cleanse(pem, pem_len);
    OPENSSL_free(pem);
}

int strim_pki_create_ca(const char *common_name, int validity_days,
                        struct strim_pki_key **out_key,
                        struct strim_pki_cert **out_cert, char *error,
                        size_t error_size)
{
    struct cert_spec spec;
    EVP_PKEY *pkey = NULL;
    X509 *x509 = NULL;
    struct strim_pki_key *key = NULL;
    struct strim_pki_cert *cert = NULL;

    clear_error_buffer(error, error_size);
    if (out_key)
        *out_key = NULL;
    if (out_cert)
        *out_cert = NULL;
    if (!out_key || !out_cert) {
        set_error(error, error_size, "output pointers must not be null");
        return -1;
    }
    if (validate_common_name(common_name, error, error_size) != 0 ||
        validate_validity_days(validity_days, error, error_size) != 0)
        return -1;
    pkey = generate_p256_key(error, error_size);
    if (!pkey)
        return -1;
    spec.common_name = common_name;
    spec.validity_days = validity_days;
    spec.is_ca = 1;
    spec.eku = 0;
    spec.dns_names = NULL;
    spec.dns_name_count = 0;
    x509 = build_certificate(NULL, pkey, pkey, &spec, error, error_size);
    if (!x509) {
        EVP_PKEY_free(pkey);
        return -1;
    }
    key = wrap_key(pkey, error, error_size);
    if (!key) {
        EVP_PKEY_free(pkey);
        X509_free(x509);
        return -1;
    }
    cert = wrap_cert(x509, error, error_size);
    if (!cert) {
        strim_pki_key_free(key);
        X509_free(x509);
        return -1;
    }
    *out_key = key;
    *out_cert = cert;
    return 0;
}

int strim_pki_issue_server_cert(const struct strim_pki_cert *ca_cert,
                                const struct strim_pki_key *ca_key,
                                const char *common_name,
                                const char *const *dns_names,
                                size_t dns_name_count, int validity_days,
                                struct strim_pki_key **out_key,
                                struct strim_pki_cert **out_cert, char *error,
                                size_t error_size)
{
    return issue_certificate(ca_cert, ca_key, common_name, dns_names,
                             dns_name_count, validity_days,
                             STRIM_PKI_EKU_SERVER_AUTH, out_key, out_cert,
                             error, error_size);
}

int strim_pki_issue_client_cert(const struct strim_pki_cert *ca_cert,
                                const struct strim_pki_key *ca_key,
                                const char *common_name, int validity_days,
                                struct strim_pki_key **out_key,
                                struct strim_pki_cert **out_cert, char *error,
                                size_t error_size)
{
    return issue_certificate(ca_cert, ca_key, common_name, NULL, 0,
                             validity_days, STRIM_PKI_EKU_CLIENT_AUTH, out_key,
                             out_cert, error, error_size);
}

void strim_pki_cert_free(struct strim_pki_cert *cert)
{
    if (!cert)
        return;
    X509_free(cert->x509);
    OPENSSL_clear_free(cert, sizeof(*cert));
}

int strim_pki_cert_to_pem(const struct strim_pki_cert *cert, char **out_pem,
                          size_t *out_len, char *error, size_t error_size)
{
    BIO *bio = NULL;
    int rc = -1;

    clear_error_buffer(error, error_size);
    if (out_pem)
        *out_pem = NULL;
    if (out_len)
        *out_len = 0;
    if (!cert || !cert->x509 || !out_pem || !out_len) {
        set_error(error, error_size, "invalid arguments");
        return -1;
    }
    bio = BIO_new(BIO_s_mem());
    if (!bio) {
        set_openssl_error(error, error_size, "failed to allocate PEM buffer");
        return -1;
    }
    if (PEM_write_bio_X509(bio, cert->x509) != 1) {
        set_openssl_error(error, error_size,
                          "failed to encode certificate PEM");
        goto out;
    }
    if (bio_to_buffer(bio, out_pem, out_len, error, error_size) != 0)
        goto out;
    rc = 0;
out:
    BIO_free(bio);
    return rc;
}

int strim_pki_cert_from_pem(const char *pem, size_t pem_len,
                            struct strim_pki_cert **out, char *error,
                            size_t error_size)
{
    BIO *bio = NULL;
    X509 *x509 = NULL;
    struct strim_pki_cert *cert = NULL;
    int rc = -1;

    clear_error_buffer(error, error_size);
    if (out)
        *out = NULL;
    if (!pem || pem_len == 0 || !out) {
        set_error(error, error_size, "PEM data is required");
        return -1;
    }
    if (pem_len > (size_t)INT_MAX) {
        set_error(error, error_size, "PEM data is too large");
        return -1;
    }
    bio = BIO_new_mem_buf(pem, (int)pem_len);
    if (!bio) {
        set_openssl_error(error, error_size,
                          "failed to allocate PEM input buffer");
        return -1;
    }
    x509 = PEM_read_bio_X509(bio, NULL, reject_password_cb, NULL);
    if (!x509) {
        set_openssl_error(error, error_size,
                          "failed to parse certificate PEM");
        goto out;
    }
    cert = wrap_cert(x509, error, error_size);
    if (!cert)
        goto out;
    x509 = NULL;
    *out = cert;
    rc = 0;
out:
    X509_free(x509);
    BIO_free(bio);
    if (rc != 0)
        ERR_clear_error();
    return rc;
}

int strim_pki_cert_key_match(const struct strim_pki_cert *cert,
                             const struct strim_pki_key *key, int *out_match,
                             char *error, size_t error_size)
{
    int rc;

    clear_error_buffer(error, error_size);
    if (out_match)
        *out_match = 0;
    if (!cert || !cert->x509 || !key || !key->pkey || !out_match) {
        set_error(error, error_size, "invalid arguments");
        return -1;
    }
    rc = X509_check_private_key(cert->x509, key->pkey);
    if (rc == 1) {
        *out_match = 1;
        return 0;
    }
    if (rc < 0) {
        set_openssl_error(error, error_size,
                          "failed to check certificate and key match");
        return -1;
    }
    ERR_clear_error();
    *out_match = 0;
    return 0;
}

int strim_pki_verify_chain(const struct strim_pki_cert *leaf,
                           const struct strim_pki_cert *ca, int *out_verified,
                           char *error, size_t error_size)
{
    X509_STORE *store = NULL;
    X509_STORE_CTX *ctx = NULL;
    int rc;
    int result = -1;

    clear_error_buffer(error, error_size);
    if (out_verified)
        *out_verified = 0;
    if (!leaf || !leaf->x509 || !ca || !ca->x509 || !out_verified) {
        set_error(error, error_size, "invalid arguments");
        return -1;
    }
    store = X509_STORE_new();
    if (!store) {
        set_openssl_error(error, error_size,
                          "failed to allocate certificate store");
        return -1;
    }
    if (X509_STORE_add_cert(store, ca->x509) != 1) {
        set_openssl_error(error, error_size,
                          "failed to add CA certificate to store");
        goto out;
    }
    ctx = X509_STORE_CTX_new();
    if (!ctx) {
        set_openssl_error(error, error_size,
                          "failed to allocate verification context");
        goto out;
    }
    if (X509_STORE_CTX_init(ctx, store, leaf->x509, NULL) != 1) {
        set_openssl_error(error, error_size,
                          "failed to initialize verification context");
        goto out;
    }
    rc = X509_verify_cert(ctx);
    if (rc == 1) {
        *out_verified = 1;
        result = 0;
    } else if (rc == 0) {
        *out_verified = 0;
        result = 0;
        ERR_clear_error();
    } else {
        set_openssl_error(error, error_size,
                          "certificate verification failed");
    }
out:
    X509_STORE_CTX_free(ctx);
    X509_STORE_free(store);
    if (result != 0)
        ERR_clear_error();
    return result;
}

int strim_pki_cert_common_name(const struct strim_pki_cert *cert, char *out,
                               size_t out_size, char *error,
                               size_t error_size)
{
    X509_NAME *subject;
    int index;
    X509_NAME_ENTRY *entry;
    ASN1_STRING *value;
    unsigned char *utf8 = NULL;
    int length;
    int rc = -1;

    clear_error_buffer(error, error_size);
    if (out && out_size > 0)
        out[0] = '\0';
    if (!cert || !cert->x509 || !out || out_size == 0) {
        set_error(error, error_size, "invalid arguments");
        return -1;
    }
    subject = X509_get_subject_name(cert->x509);
    if (!subject) {
        set_openssl_error(error, error_size,
                          "failed to read certificate subject");
        return -1;
    }
    index = X509_NAME_get_index_by_NID(subject, NID_commonName, -1);
    if (index < 0) {
        set_error(error, error_size, "certificate has no common name");
        return -1;
    }
    entry = X509_NAME_get_entry(subject, index);
    if (!entry) {
        set_error(error, error_size, "certificate common name is missing");
        return -1;
    }
    value = X509_NAME_ENTRY_get_data(entry);
    if (!value) {
        set_error(error, error_size, "certificate common name is invalid");
        return -1;
    }
    length = ASN1_STRING_to_UTF8(&utf8, value);
    if (length < 0) {
        set_openssl_error(error, error_size,
                          "failed to decode certificate common name");
        return -1;
    }
    if (length == 0 || memchr(utf8, '\0', (size_t)length) != NULL) {
        set_error(error, error_size, "certificate common name is invalid");
        goto out;
    }
    if ((size_t)length + 1 > out_size) {
        set_error(error, error_size, "common name buffer is too small");
        goto out;
    }
    memcpy(out, utf8, (size_t)length);
    out[length] = '\0';
    rc = 0;
out:
    OPENSSL_free(utf8);
    return rc;
}

int strim_pki_cert_has_eku(const struct strim_pki_cert *cert,
                           enum strim_pki_eku eku, int *out_has, char *error,
                           size_t error_size)
{
    EXTENDED_KEY_USAGE *usage = NULL;
    int target_nid;
    int count;
    int i;
    int has = 0;
    int ext_index;

    clear_error_buffer(error, error_size);
    if (out_has)
        *out_has = 0;
    if (!cert || !cert->x509 || !out_has) {
        set_error(error, error_size, "invalid arguments");
        return -1;
    }
    if (eku == STRIM_PKI_EKU_SERVER_AUTH)
        target_nid = NID_server_auth;
    else if (eku == STRIM_PKI_EKU_CLIENT_AUTH)
        target_nid = NID_client_auth;
    else {
        set_error(error, error_size, "invalid extended key usage");
        return -1;
    }
    ext_index = X509_get_ext_by_NID(cert->x509, NID_ext_key_usage, -1);
    if (ext_index < 0)
        return 0;
    usage = X509_get_ext_d2i(cert->x509, NID_ext_key_usage, NULL, NULL);
    if (!usage) {
        set_openssl_error(error, error_size,
                          "failed to parse extended key usage extension");
        return -1;
    }
    count = sk_ASN1_OBJECT_num(usage);
    for (i = 0; i < count; i++) {
        ASN1_OBJECT *object = sk_ASN1_OBJECT_value(usage, i);

        if (object && OBJ_obj2nid(object) == target_nid) {
            has = 1;
            break;
        }
    }
    EXTENDED_KEY_USAGE_free(usage);
    *out_has = has;
    return 0;
}
