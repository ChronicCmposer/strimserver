#ifndef STRIMSERVER_OPENSSL_BRIDGE_H
#define STRIMSERVER_OPENSSL_BRIDGE_H

#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif

struct strim_pki_key;
struct strim_pki_cert;

enum strim_pki_eku {
    STRIM_PKI_EKU_SERVER_AUTH = 1,
    STRIM_PKI_EKU_CLIENT_AUTH = 2,
};

int strim_pki_generate_key(struct strim_pki_key **out, char *error,
                           size_t error_size);
void strim_pki_key_free(struct strim_pki_key *key);

int strim_pki_key_to_pem(const struct strim_pki_key *key, char **out_pem,
                         size_t *out_len, char *error, size_t error_size);
int strim_pki_key_from_pem(const char *pem, size_t pem_len,
                           struct strim_pki_key **out, char *error,
                           size_t error_size);
void strim_pki_pem_free(char *pem, size_t pem_len);

int strim_pki_create_ca(const char *common_name, int validity_days,
                        struct strim_pki_key **out_key,
                        struct strim_pki_cert **out_cert, char *error,
                        size_t error_size);
int strim_pki_issue_server_cert(const struct strim_pki_cert *ca_cert,
                                const struct strim_pki_key *ca_key,
                                const char *common_name,
                                const char *const *dns_names,
                                size_t dns_name_count, int validity_days,
                                struct strim_pki_key **out_key,
                                struct strim_pki_cert **out_cert, char *error,
                                size_t error_size);
int strim_pki_issue_client_cert(const struct strim_pki_cert *ca_cert,
                                const struct strim_pki_key *ca_key,
                                const char *common_name, int validity_days,
                                struct strim_pki_key **out_key,
                                struct strim_pki_cert **out_cert, char *error,
                                size_t error_size);

void strim_pki_cert_free(struct strim_pki_cert *cert);
int strim_pki_cert_to_pem(const struct strim_pki_cert *cert, char **out_pem,
                          size_t *out_len, char *error, size_t error_size);
int strim_pki_cert_from_pem(const char *pem, size_t pem_len,
                            struct strim_pki_cert **out, char *error,
                            size_t error_size);

int strim_pki_cert_key_match(const struct strim_pki_cert *cert,
                             const struct strim_pki_key *key, int *out_match,
                             char *error, size_t error_size);
int strim_pki_verify_chain(const struct strim_pki_cert *leaf,
                           const struct strim_pki_cert *ca,
                           int *out_verified, char *error,
                           size_t error_size);
int strim_pki_cert_common_name(const struct strim_pki_cert *cert, char *out,
                               size_t out_size, char *error,
                               size_t error_size);
int strim_pki_cert_has_eku(const struct strim_pki_cert *cert,
                           enum strim_pki_eku eku, int *out_has, char *error,
                           size_t error_size);

struct strim_tls_context;
struct strim_tls_session;

enum strim_tls_status {
    STRIM_TLS_OK = 0,
    STRIM_TLS_WANT_READ = 1,
    STRIM_TLS_WANT_WRITE = 2,
    STRIM_TLS_CLOSED = 3,
};

int strim_tls_context_new_server(const struct strim_pki_cert *cert,
                                 const struct strim_pki_key *key,
                                 const struct strim_pki_cert *ca_cert,
                                 struct strim_tls_context **out, char *error,
                                 size_t error_size);
int strim_tls_context_new_client(const struct strim_pki_cert *cert,
                                 const struct strim_pki_key *key,
                                 const struct strim_pki_cert *ca_cert,
                                 const char *server_name,
                                 struct strim_tls_context **out, char *error,
                                 size_t error_size);
void strim_tls_context_free(struct strim_tls_context *context);

int strim_tls_session_new(const struct strim_tls_context *context, int fd,
                          unsigned int timeout_ms,
                          struct strim_tls_session **out, char *error,
                          size_t error_size);
void strim_tls_session_free(struct strim_tls_session *session);

int strim_tls_session_handshake(struct strim_tls_session *session, char *error,
                                size_t error_size);
int strim_tls_session_read(struct strim_tls_session *session, void *buf,
                           size_t buf_size, size_t *out_read, char *error,
                           size_t error_size);
int strim_tls_session_write(struct strim_tls_session *session, const void *buf,
                            size_t buf_size, size_t *out_written, char *error,
                            size_t error_size);
int strim_tls_session_shutdown(struct strim_tls_session *session, char *error,
                               size_t error_size);
int strim_tls_session_peer_verified(const struct strim_tls_session *session,
                                   int *out_verified, char *error,
                                   size_t error_size);
int strim_tls_session_peer_common_name(const struct strim_tls_session *session,
                                       char *out, size_t out_size,
                                       char *error, size_t error_size);

#ifdef __cplusplus
}
#endif

#endif
