#include "openssl_bridge.h"

#include <stdio.h>
#include <string.h>

static int check(int condition, const char *what, int line)
{
    if (condition)
        return 0;
    fprintf(stderr, "openssl_bridge_test: FAIL line %d: %s\n", line, what);
    return 1;
}

#define CHECK(condition)                                                       \
    do {                                                                       \
        if (check((condition), #condition, __LINE__) != 0)                     \
            return 1;                                                          \
    } while (0)

static int test_key_generation(void)
{
    struct strim_pki_key *key = NULL;
    struct strim_pki_key *parsed = NULL;
    char *pem = NULL;
    size_t pem_len = 0;
    char error[256];
    const char *bad_pem = "not a private key";

    CHECK(strim_pki_generate_key(&key, error, sizeof(error)) == 0);
    CHECK(key != NULL);
    CHECK(strim_pki_key_to_pem(key, &pem, &pem_len, error, sizeof(error)) ==
          0);
    CHECK(pem != NULL && pem_len > 0);
    CHECK(strstr(pem, "PRIVATE KEY") != NULL);
    CHECK(strim_pki_key_from_pem(pem, pem_len, &parsed, error,
                                 sizeof(error)) == 0);
    CHECK(parsed != NULL);
    strim_pki_pem_free(pem, pem_len);
    pem = NULL;
    pem_len = 0;
    strim_pki_key_free(parsed);
    parsed = NULL;
    CHECK(strim_pki_key_from_pem(bad_pem, strlen(bad_pem), &parsed, error,
                                 sizeof(error)) != 0);
    CHECK(parsed == NULL);
    CHECK(error[0] != '\0');
    CHECK(strstr(error, "PRIVATE KEY") == NULL);
    CHECK(strim_pki_key_from_pem("", 0, &parsed, error, sizeof(error)) != 0);
    CHECK(parsed == NULL);
    CHECK(strim_pki_key_to_pem(NULL, &pem, &pem_len, error, sizeof(error)) !=
          0);
    CHECK(pem == NULL && pem_len == 0);
    CHECK(strim_pki_generate_key(NULL, error, sizeof(error)) != 0);
    CHECK(error[0] != '\0');
    strim_pki_pem_free(NULL, 0);
    strim_pki_key_free(NULL);
    strim_pki_cert_free(NULL);
    strim_pki_key_free(key);
    return 0;
}

static int test_ca_and_issuance(void)
{
    struct strim_pki_key *ca_key = NULL;
    struct strim_pki_cert *ca_cert = NULL;
    struct strim_pki_key *other_key = NULL;
    struct strim_pki_cert *other_cert = NULL;
    struct strim_pki_key *server_key = NULL;
    struct strim_pki_cert *server_cert = NULL;
    struct strim_pki_key *client_key = NULL;
    struct strim_pki_cert *client_cert = NULL;
    struct strim_pki_key *parsed_key = NULL;
    struct strim_pki_cert *parsed_cert = NULL;
    struct strim_pki_key *failed_key = NULL;
    struct strim_pki_cert *failed_cert = NULL;
    const char *dns_names[] = {"strim.example.test", "alt.example.test"};
    const char *empty_dns[] = {""};
    char common_name[256];
    char tiny[4];
    char error[256];
    char *pem = NULL;
    size_t pem_len = 0;
    int flag = 0;

    CHECK(strim_pki_create_ca("Strimserver Test CA", 365, &ca_key, &ca_cert,
                              error, sizeof(error)) == 0);
    CHECK(ca_key != NULL && ca_cert != NULL);
    CHECK(strim_pki_cert_common_name(ca_cert, common_name,
                                     sizeof(common_name), error,
                                     sizeof(error)) == 0);
    CHECK(strcmp(common_name, "Strimserver Test CA") == 0);
    CHECK(strim_pki_cert_has_eku(ca_cert, STRIM_PKI_EKU_SERVER_AUTH, &flag,
                                 error, sizeof(error)) == 0);
    CHECK(flag == 0);
    CHECK(strim_pki_cert_has_eku(ca_cert, STRIM_PKI_EKU_CLIENT_AUTH, &flag,
                                 error, sizeof(error)) == 0);
    CHECK(flag == 0);
    CHECK(strim_pki_cert_key_match(ca_cert, ca_key, &flag, error,
                                   sizeof(error)) == 0);
    CHECK(flag == 1);
    CHECK(strim_pki_verify_chain(ca_cert, ca_cert, &flag, error,
                                 sizeof(error)) == 0);
    CHECK(flag == 1);

    CHECK(strim_pki_create_ca("Other Test CA", 365, &other_key, &other_cert,
                              error, sizeof(error)) == 0);
    CHECK(other_key != NULL && other_cert != NULL);
    CHECK(strim_pki_cert_key_match(ca_cert, other_key, &flag, error,
                                   sizeof(error)) == 0);
    CHECK(flag == 0);

    CHECK(strim_pki_issue_server_cert(
              ca_cert, ca_key, "strim.example.test", dns_names, 2, 30,
              &server_key, &server_cert, error, sizeof(error)) == 0);
    CHECK(server_key != NULL && server_cert != NULL);
    CHECK(strim_pki_verify_chain(server_cert, ca_cert, &flag, error,
                                 sizeof(error)) == 0);
    CHECK(flag == 1);
    CHECK(strim_pki_verify_chain(server_cert, other_cert, &flag, error,
                                 sizeof(error)) == 0);
    CHECK(flag == 0);
    CHECK(strim_pki_cert_key_match(server_cert, server_key, &flag, error,
                                   sizeof(error)) == 0);
    CHECK(flag == 1);
    CHECK(strim_pki_cert_key_match(server_cert, ca_key, &flag, error,
                                   sizeof(error)) == 0);
    CHECK(flag == 0);
    CHECK(strim_pki_cert_common_name(server_cert, common_name,
                                     sizeof(common_name), error,
                                     sizeof(error)) == 0);
    CHECK(strcmp(common_name, "strim.example.test") == 0);
    CHECK(strim_pki_cert_has_eku(server_cert, STRIM_PKI_EKU_SERVER_AUTH, &flag,
                                 error, sizeof(error)) == 0);
    CHECK(flag == 1);
    CHECK(strim_pki_cert_has_eku(server_cert, STRIM_PKI_EKU_CLIENT_AUTH, &flag,
                                 error, sizeof(error)) == 0);
    CHECK(flag == 0);
    CHECK(strim_pki_cert_common_name(server_cert, tiny, sizeof(tiny), error,
                                     sizeof(error)) != 0);
    CHECK(error[0] != '\0');

    CHECK(strim_pki_cert_to_pem(server_cert, &pem, &pem_len, error,
                                sizeof(error)) == 0);
    CHECK(pem != NULL && pem_len > 0);
    CHECK(strstr(pem, "BEGIN CERTIFICATE") != NULL);
    CHECK(strim_pki_cert_from_pem(pem, pem_len, &parsed_cert, error,
                                  sizeof(error)) == 0);
    CHECK(parsed_cert != NULL);
    CHECK(strim_pki_verify_chain(parsed_cert, ca_cert, &flag, error,
                                 sizeof(error)) == 0);
    CHECK(flag == 1);
    CHECK(strim_pki_cert_key_match(parsed_cert, server_key, &flag, error,
                                   sizeof(error)) == 0);
    CHECK(flag == 1);
    strim_pki_pem_free(pem, pem_len);
    pem = NULL;
    pem_len = 0;
    strim_pki_cert_free(parsed_cert);
    parsed_cert = NULL;
    CHECK(strim_pki_cert_from_pem("garbage", 7, &parsed_cert, error,
                                  sizeof(error)) != 0);
    CHECK(parsed_cert == NULL);
    CHECK(error[0] != '\0');
    CHECK(strstr(error, "BEGIN CERTIFICATE") == NULL);

    CHECK(strim_pki_issue_client_cert(ca_cert, ca_key, "streamer-mac", 30,
                                      &client_key, &client_cert, error,
                                      sizeof(error)) == 0);
    CHECK(client_key != NULL && client_cert != NULL);
    CHECK(strim_pki_verify_chain(client_cert, ca_cert, &flag, error,
                                 sizeof(error)) == 0);
    CHECK(flag == 1);
    CHECK(strim_pki_cert_key_match(client_cert, client_key, &flag, error,
                                   sizeof(error)) == 0);
    CHECK(flag == 1);
    CHECK(strim_pki_cert_common_name(client_cert, common_name,
                                     sizeof(common_name), error,
                                     sizeof(error)) == 0);
    CHECK(strcmp(common_name, "streamer-mac") == 0);
    CHECK(strim_pki_cert_has_eku(client_cert, STRIM_PKI_EKU_CLIENT_AUTH, &flag,
                                 error, sizeof(error)) == 0);
    CHECK(flag == 1);
    CHECK(strim_pki_cert_has_eku(client_cert, STRIM_PKI_EKU_SERVER_AUTH, &flag,
                                 error, sizeof(error)) == 0);
    CHECK(flag == 0);
    CHECK(strim_pki_cert_key_match(client_cert, server_key, &flag, error,
                                   sizeof(error)) == 0);
    CHECK(flag == 0);

    CHECK(strim_pki_key_to_pem(client_key, &pem, &pem_len, error,
                               sizeof(error)) == 0);
    CHECK(pem != NULL && pem_len > 0);
    CHECK(strim_pki_key_from_pem(pem, pem_len, &parsed_key, error,
                                 sizeof(error)) == 0);
    CHECK(parsed_key != NULL);
    CHECK(strim_pki_cert_key_match(client_cert, parsed_key, &flag, error,
                                   sizeof(error)) == 0);
    CHECK(flag == 1);
    strim_pki_pem_free(pem, pem_len);
    pem = NULL;
    pem_len = 0;
    strim_pki_key_free(parsed_key);
    parsed_key = NULL;

    CHECK(strim_pki_issue_server_cert(ca_cert, other_key,
                                      "mismatch.example.test", dns_names, 1,
                                      30, &failed_key, &failed_cert, error,
                                      sizeof(error)) != 0);
    CHECK(failed_key == NULL && failed_cert == NULL);
    CHECK(error[0] != '\0');
    CHECK(strim_pki_issue_server_cert(ca_cert, ca_key, "strim.example.test",
                                      NULL, 0, 30, &failed_key, &failed_cert,
                                      error, sizeof(error)) != 0);
    CHECK(failed_key == NULL && failed_cert == NULL);
    CHECK(strim_pki_issue_server_cert(ca_cert, ca_key, "strim.example.test",
                                      empty_dns, 1, 30, &failed_key,
                                      &failed_cert, error, sizeof(error)) != 0);
    CHECK(failed_key == NULL && failed_cert == NULL);
    CHECK(strim_pki_issue_server_cert(ca_cert, ca_key, "", dns_names, 1, 30,
                                      &failed_key, &failed_cert, error,
                                      sizeof(error)) != 0);
    CHECK(failed_key == NULL && failed_cert == NULL);
    CHECK(strim_pki_issue_client_cert(server_cert, server_key, "client", 30,
                                      &failed_key, &failed_cert, error,
                                      sizeof(error)) != 0);
    CHECK(failed_key == NULL && failed_cert == NULL);

    CHECK(strim_pki_create_ca("", 365, &failed_key, &failed_cert, error,
                              sizeof(error)) != 0);
    CHECK(failed_key == NULL && failed_cert == NULL);
    CHECK(strim_pki_create_ca("Test CA", 0, &failed_key, &failed_cert, error,
                              sizeof(error)) != 0);
    CHECK(failed_key == NULL && failed_cert == NULL);
    CHECK(strim_pki_create_ca("Test CA", 36501, &failed_key, &failed_cert,
                              error, sizeof(error)) != 0);
    CHECK(failed_key == NULL && failed_cert == NULL);
    CHECK(strim_pki_cert_has_eku(ca_cert, (enum strim_pki_eku)99, &flag, error,
                                 sizeof(error)) != 0);
    CHECK(error[0] != '\0');

    strim_pki_key_free(ca_key);
    strim_pki_cert_free(ca_cert);
    strim_pki_key_free(other_key);
    strim_pki_cert_free(other_cert);
    strim_pki_key_free(server_key);
    strim_pki_cert_free(server_cert);
    strim_pki_key_free(client_key);
    strim_pki_cert_free(client_cert);
    return 0;
}

int main(void)
{
    if (test_key_generation() != 0)
        return 1;
    if (test_ca_and_issuance() != 0)
        return 1;
    printf("openssl_bridge_test: PASS\n");
    return 0;
}
