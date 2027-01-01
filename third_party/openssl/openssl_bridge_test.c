#include "openssl_bridge.h"

#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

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


static int set_nonblocking_pair(int fds[2])
{
    for (int i = 0; i < 2; i++) {
        int flags = fcntl(fds[i], F_GETFL, 0);
        if (flags < 0)
            return -1;
        if (fcntl(fds[i], F_SETFL, flags | O_NONBLOCK) < 0)
            return -1;
    }
    return 0;
}

static int drive_handshake(struct strim_tls_session *server,
                           struct strim_tls_session *client, char *error,
                           size_t error_size)
{
    int server_done = 0;
    int client_done = 0;

    for (int i = 0; i < 10000; i++) {
        if (!server_done) {
            int rc = strim_tls_session_handshake(server, error, error_size);
            if (rc == STRIM_TLS_OK)
                server_done = 1;
            else if (rc < 0)
                return -1;
        }
        if (!client_done) {
            int rc = strim_tls_session_handshake(client, error, error_size);
            if (rc == STRIM_TLS_OK)
                client_done = 1;
            else if (rc < 0)
                return -1;
        }
        if (server_done && client_done)
            return 0;
    }
    snprintf(error, error_size, "TLS handshake did not converge");
    return -1;
}

static int drive_shutdown(struct strim_tls_session *first,
                          struct strim_tls_session *second, char *error,
                          size_t error_size)
{
    int first_done = 0;
    int second_done = 0;

    for (int i = 0; i < 1000; i++) {
        if (!first_done) {
            int rc = strim_tls_session_shutdown(first, error, error_size);
            if (rc == STRIM_TLS_OK)
                first_done = 1;
            else if (rc < 0)
                return -1;
        }
        if (!second_done) {
            int rc = strim_tls_session_shutdown(second, error, error_size);
            if (rc == STRIM_TLS_OK)
                second_done = 1;
            else if (rc < 0)
                return -1;
        }
        if (first_done && second_done)
            return 0;
    }
    snprintf(error, error_size, "TLS shutdown did not converge");
    return -1;
}

static int test_tls_mtls_and_teardown(void)
{
    struct strim_pki_key *ca_key = NULL;
    struct strim_pki_cert *ca_cert = NULL;
    struct strim_pki_key *server_key = NULL;
    struct strim_pki_cert *server_cert = NULL;
    struct strim_pki_key *client_key = NULL;
    struct strim_pki_cert *client_cert = NULL;
    struct strim_tls_context *server_ctx = NULL;
    struct strim_tls_context *client_ctx = NULL;
    struct strim_tls_session *server = NULL;
    struct strim_tls_session *client = NULL;
    const char *dns_names[] = {"strim.example.test"};
    int fds[2] = {-1, -1};
    int verified = 0;
    char common_name[256];
    char error[256];
    unsigned char buffer[32];
    size_t bytes = 0;
    const char client_message[] = "ping";
    const char server_message[] = "pong";

    CHECK(strim_pki_create_ca("TLS Test CA", 365, &ca_key, &ca_cert, error,
                              sizeof(error)) == 0);
    CHECK(strim_pki_issue_server_cert(ca_cert, ca_key, "strim.example.test",
                                      dns_names, 1, 30, &server_key,
                                      &server_cert, error,
                                      sizeof(error)) == 0);
    CHECK(strim_pki_issue_client_cert(ca_cert, ca_key, "streamer-mac", 30,
                                      &client_key, &client_cert, error,
                                      sizeof(error)) == 0);
    CHECK(strim_tls_context_new_server(server_cert, server_key, ca_cert,
                                       &server_ctx, error,
                                       sizeof(error)) == 0);
    CHECK(server_ctx != NULL);
    CHECK(strim_tls_context_new_client(client_cert, client_key, ca_cert,
                                       "strim.example.test", &client_ctx,
                                       error, sizeof(error)) == 0);
    CHECK(client_ctx != NULL);
    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0);
    CHECK(set_nonblocking_pair(fds) == 0);
    CHECK(strim_tls_session_new(server_ctx, fds[0], 0, &server, error,
                                sizeof(error)) == 0);
    CHECK(strim_tls_session_new(client_ctx, fds[1], 0, &client, error,
                                sizeof(error)) == 0);
    CHECK(drive_handshake(server, client, error, sizeof(error)) == 0);
    CHECK(strim_tls_session_peer_verified(server, &verified, error,
                                          sizeof(error)) == 0);
    CHECK(verified == 1);
    CHECK(strim_tls_session_peer_verified(client, &verified, error,
                                          sizeof(error)) == 0);
    CHECK(verified == 1);
    CHECK(strim_tls_session_peer_common_name(server, common_name,
                                             sizeof(common_name), error,
                                             sizeof(error)) == 0);
    CHECK(strcmp(common_name, "streamer-mac") == 0);
    CHECK(strim_tls_session_peer_common_name(client, common_name,
                                             sizeof(common_name), error,
                                             sizeof(error)) == 0);
    CHECK(strcmp(common_name, "strim.example.test") == 0);
    CHECK(strim_tls_session_write(client, client_message,
                                  strlen(client_message), &bytes, error,
                                  sizeof(error)) == STRIM_TLS_OK);
    CHECK(bytes == strlen(client_message));
    memset(buffer, 0, sizeof(buffer));
    CHECK(strim_tls_session_read(server, buffer, sizeof(buffer), &bytes,
                                 error, sizeof(error)) == STRIM_TLS_OK);
    CHECK(bytes == strlen(client_message));
    CHECK(memcmp(buffer, client_message, strlen(client_message)) == 0);
    CHECK(strim_tls_session_write(server, server_message,
                                  strlen(server_message), &bytes, error,
                                  sizeof(error)) == STRIM_TLS_OK);
    CHECK(bytes == strlen(server_message));
    memset(buffer, 0, sizeof(buffer));
    CHECK(strim_tls_session_read(client, buffer, sizeof(buffer), &bytes,
                                 error, sizeof(error)) == STRIM_TLS_OK);
    CHECK(bytes == strlen(server_message));
    CHECK(memcmp(buffer, server_message, strlen(server_message)) == 0);
    CHECK(drive_shutdown(server, client, error, sizeof(error)) == 0);
    strim_tls_session_free(client);
    strim_tls_session_free(server);
    strim_tls_context_free(client_ctx);
    strim_tls_context_free(server_ctx);
    close(fds[0]);
    close(fds[1]);
    strim_pki_key_free(client_key);
    strim_pki_cert_free(client_cert);
    strim_pki_key_free(server_key);
    strim_pki_cert_free(server_cert);
    strim_pki_key_free(ca_key);
    strim_pki_cert_free(ca_cert);
    return 0;
}

static int run_handshake_until_failure(struct strim_tls_context *server_ctx,
                                       struct strim_tls_context *client_ctx,
                                       char *error, size_t error_size)
{
    struct strim_tls_session *server = NULL;
    struct strim_tls_session *client = NULL;
    int fds[2] = {-1, -1};
    int rc = 0;

    if (socketpair(AF_UNIX, SOCK_STREAM, 0, fds) != 0)
        return 0;
    if (set_nonblocking_pair(fds) != 0) {
        close(fds[0]);
        close(fds[1]);
        return 0;
    }
    if (strim_tls_session_new(server_ctx, fds[0], 0, &server, error,
                              error_size) != 0 ||
        strim_tls_session_new(client_ctx, fds[1], 0, &client, error,
                              error_size) != 0) {
        rc = 0;
    } else {
        rc = drive_handshake(server, client, error, error_size) != 0;
    }
    strim_tls_session_free(client);
    strim_tls_session_free(server);
    close(fds[0]);
    close(fds[1]);
    return rc;
}

static int test_tls_rejections(void)
{
    struct strim_pki_key *ca_key = NULL;
    struct strim_pki_cert *ca_cert = NULL;
    struct strim_pki_key *other_ca_key = NULL;
    struct strim_pki_cert *other_ca_cert = NULL;
    struct strim_pki_key *server_key = NULL;
    struct strim_pki_cert *server_cert = NULL;
    struct strim_pki_key *client_key = NULL;
    struct strim_pki_cert *client_cert = NULL;
    struct strim_pki_key *untrusted_client_key = NULL;
    struct strim_pki_cert *untrusted_client_cert = NULL;
    struct strim_tls_context *server_ctx = NULL;
    struct strim_tls_context *client_ctx = NULL;
    struct strim_tls_context *unused_ctx = NULL;
    struct strim_tls_session *session = NULL;
    const char *dns_names[] = {"strim.example.test"};
    char common_name[256];
    char error[256];
    int fds[2] = {-1, -1};
    int verified = 0;

    CHECK(strim_pki_create_ca("TLS Test CA", 365, &ca_key, &ca_cert, error,
                              sizeof(error)) == 0);
    CHECK(strim_pki_create_ca("Untrusted CA", 365, &other_ca_key,
                              &other_ca_cert, error, sizeof(error)) == 0);
    CHECK(strim_pki_issue_server_cert(ca_cert, ca_key, "strim.example.test",
                                      dns_names, 1, 30, &server_key,
                                      &server_cert, error,
                                      sizeof(error)) == 0);
    CHECK(strim_pki_issue_client_cert(ca_cert, ca_key, "streamer-mac", 30,
                                      &client_key, &client_cert, error,
                                      sizeof(error)) == 0);
    CHECK(strim_pki_issue_client_cert(other_ca_cert, other_ca_key, "rogue",
                                      30, &untrusted_client_key,
                                      &untrusted_client_cert, error,
                                      sizeof(error)) == 0);
    CHECK(strim_tls_context_new_server(server_cert, server_key, ca_cert,
                                       &server_ctx, error,
                                       sizeof(error)) == 0);
    CHECK(strim_tls_context_new_client(untrusted_client_cert,
                                       untrusted_client_key, ca_cert,
                                       "strim.example.test", &client_ctx,
                                       error, sizeof(error)) == 0);
    error[0] = '\0';
    CHECK(run_handshake_until_failure(server_ctx, client_ctx, error,
                                      sizeof(error)) == 1);
    CHECK(error[0] != '\0');
    strim_tls_context_free(client_ctx);
    client_ctx = NULL;

    CHECK(strim_tls_context_new_client(client_cert, client_key, ca_cert,
                                       "wrong.example.test", &client_ctx,
                                       error, sizeof(error)) == 0);
    error[0] = '\0';
    CHECK(run_handshake_until_failure(server_ctx, client_ctx, error,
                                      sizeof(error)) == 1);
    CHECK(error[0] != '\0');
    strim_tls_context_free(client_ctx);
    client_ctx = NULL;

    CHECK(strim_tls_context_new_client(NULL, NULL, ca_cert,
                                       "strim.example.test", &client_ctx,
                                       error, sizeof(error)) == 0);
    error[0] = '\0';
    CHECK(run_handshake_until_failure(server_ctx, client_ctx, error,
                                      sizeof(error)) == 1);
    CHECK(error[0] != '\0');
    strim_tls_context_free(client_ctx);
    client_ctx = NULL;

    CHECK(strim_tls_context_new_client(client_cert, client_key,
                                       other_ca_cert, "strim.example.test",
                                       &client_ctx, error,
                                       sizeof(error)) == 0);
    error[0] = '\0';
    CHECK(run_handshake_until_failure(server_ctx, client_ctx, error,
                                      sizeof(error)) == 1);
    CHECK(error[0] != '\0');
    strim_tls_context_free(client_ctx);
    client_ctx = NULL;

    CHECK(strim_tls_context_new_server(NULL, server_key, ca_cert,
                                       &unused_ctx, error,
                                       sizeof(error)) != 0);
    CHECK(unused_ctx == NULL);
    CHECK(strim_tls_context_new_client(client_cert, NULL, ca_cert,
                                       "strim.example.test", &unused_ctx,
                                       error, sizeof(error)) != 0);
    CHECK(strim_tls_context_new_client(client_cert, client_key, ca_cert, "",
                                       &unused_ctx, error,
                                       sizeof(error)) != 0);
    CHECK(strim_tls_context_new_client(client_cert, client_key, ca_cert,
                                       "strim.example.test", NULL, error,
                                       sizeof(error)) != 0);
    CHECK(strim_tls_session_new(NULL, 0, 0, &session, error,
                                sizeof(error)) != 0);
    CHECK(strim_tls_session_new(server_ctx, -1, 0, &session, error,
                                sizeof(error)) != 0);
    CHECK(strim_tls_session_new(server_ctx, 0, 600001, &session, error,
                                sizeof(error)) != 0);

    CHECK(socketpair(AF_UNIX, SOCK_STREAM, 0, fds) == 0);
    CHECK(strim_tls_session_new(server_ctx, fds[0], 0, &session, error,
                                sizeof(error)) == 0);
    CHECK(strim_tls_session_peer_verified(session, &verified, error,
                                          sizeof(error)) == 0);
    CHECK(verified == 0);
    error[0] = '\0';
    CHECK(strim_tls_session_peer_common_name(session, common_name,
                                             sizeof(common_name), error,
                                             sizeof(error)) != 0);
    CHECK(error[0] != '\0');
    CHECK(strim_tls_session_handshake(session, error, sizeof(error)) ==
          STRIM_TLS_WANT_READ);
    strim_tls_session_free(session);
    session = NULL;
    CHECK(strim_tls_session_new(server_ctx, fds[0], 50, &session, error,
                                sizeof(error)) == 0);
    error[0] = '\0';
    CHECK(strim_tls_session_handshake(session, error, sizeof(error)) == -1);
    CHECK(strstr(error, "timed out") != NULL);
    strim_tls_session_free(session);
    close(fds[0]);
    close(fds[1]);
    strim_tls_context_free(server_ctx);
    strim_pki_key_free(untrusted_client_key);
    strim_pki_cert_free(untrusted_client_cert);
    strim_pki_key_free(client_key);
    strim_pki_cert_free(client_cert);
    strim_pki_key_free(server_key);
    strim_pki_cert_free(server_cert);
    strim_pki_key_free(other_ca_key);
    strim_pki_cert_free(other_ca_cert);
    strim_pki_key_free(ca_key);
    strim_pki_cert_free(ca_cert);
    return 0;
}

int main(void)
{
    if (test_key_generation() != 0)
        return 1;
    if (test_ca_and_issuance() != 0)
        return 1;
    if (test_tls_mtls_and_teardown() != 0)
        return 1;
    if (test_tls_rejections() != 0)
        return 1;
    printf("openssl_bridge_test: PASS\n");
    return 0;
}
