#include <openssl/crypto.h>
#include <openssl/evp.h>
#include <openssl/opensslv.h>
#include <openssl/ssl.h>

#include <stdio.h>
#include <string.h>

static int fail(const char *what)
{
    fprintf(stderr, "openssl smoke test FAILED: %s\n", what);
    return 1;
}

int main(void)
{
    static const unsigned char expected_sha256[32] = {
        0xba, 0x78, 0x16, 0xbf, 0x8f, 0x01, 0xcf, 0xea,
        0x41, 0x41, 0x40, 0xde, 0x5d, 0xae, 0x22, 0x23,
        0xb0, 0x03, 0x61, 0xa3, 0x96, 0x17, 0x7a, 0x9c,
        0xb4, 0x10, 0xff, 0x61, 0xf2, 0x00, 0x15, 0xad,
    };
    const char *version = OpenSSL_version(OPENSSL_VERSION);
    unsigned char digest[32];
    unsigned int digest_len = 0;
    SSL_CTX *ctx;

    if (version == NULL || strcmp(version, OPENSSL_VERSION_TEXT) != 0)
        return fail("runtime version does not match compile-time version");
    if (OpenSSL_version_num() != OPENSSL_VERSION_NUMBER)
        return fail("runtime version number does not match compile-time number");

    if (EVP_Digest("abc", 3, digest, &digest_len, EVP_sha256(), NULL) != 1)
        return fail("EVP_Digest(SHA-256) failed");
    if (digest_len != sizeof(expected_sha256) ||
        memcmp(digest, expected_sha256, sizeof(expected_sha256)) != 0)
        return fail("SHA-256 of abc did not match expected digest");

    ctx = SSL_CTX_new(TLS_client_method());
    if (ctx == NULL)
        return fail("SSL_CTX_new(TLS_client_method) failed");
    SSL_CTX_free(ctx);

    printf("openssl_smoke_test: PASS: %s, SHA-256, TLS_client_method\n", version);
    return 0;
}
