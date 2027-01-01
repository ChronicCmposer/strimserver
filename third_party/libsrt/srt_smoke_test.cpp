/*
 * Smoke test for the vendored SRT 1.5.7 build (OpenSSL EVP crypto backend).
 *
 * Starts the SRT runtime, checks the compiled-in version against the
 * committed version.h, then performs a real encrypted loopback round trip:
 * a listener and a caller on 127.0.0.1 both configured with SRTO_PASSPHRASE
 * and the caller with SRTO_PBKEYLEN, completing the SRT handshake, sending a
 * small message, and receiving it on the other side. This exercises the
 * C++ SRT core (srt_startup/srt_cleanup), the version plumbing, and the
 * OpenSSL EVP crypto backend at runtime, so a broken source list, missing
 * backend, or mismatched version.h fails here.
 *
 * The test is deterministic and cannot hang: sockets get send/recv and
 * connect timeouts, SRTO_LINGER is 0, and if the connect fails the listener is
 * closed before joining the accept thread so the blocked srt_accept wakes up
 * with SRT_ESCLOSED. The accepted socket must report SRTO_KMSTATE as
 * SRT_KM_S_SECURED, so a config-only (not actually encrypted) path fails.
 */

#include "srt.h"

#include <arpa/inet.h>
#include <netinet/in.h>

#include <cstdio>
#include <cstring>
#include <thread>

namespace {

constexpr int kTimeoutMs = 3000;
constexpr int kPbKeyLen = 16; // AES-128
constexpr char kPassphrase[] = "srt-smoke-passphrase"; // SRT requires >= 10 chars

// Closes an SRT socket on scope exit so every failure path leaves no socket
// open, without repetitive cleanup branches.
struct SocketGuard
{
  SRTSOCKET sock = SRT_INVALID_SOCK;

  ~SocketGuard()
  {
    if (sock != SRT_INVALID_SOCK)
    {
      srt_close(sock);
    }
  }
};

bool set_int_option(SRTSOCKET sock, SRT_SOCKOPT option, int value, const char* name)
{
  if (srt_setsockflag(sock, option, &value, sizeof(value)) == 0)
  {
    return true;
  }

  std::fprintf(stderr, "srt_smoke_test: setting %s = %d failed: %s\n", name,
               value, srt_getlasterror_str());
  return false;
}

bool set_passphrase(SRTSOCKET sock, const char* role)
{
  if (srt_setsockflag(sock, SRTO_PASSPHRASE, kPassphrase,
                      sizeof(kPassphrase) - 1) == 0)
  {
    return true;
  }

  std::fprintf(stderr, "srt_smoke_test: %s: setting SRTO_PASSPHRASE failed: %s\n",
               role, srt_getlasterror_str());
  return false;
}

// Applies the shared timeout/linger/encryption options to one socket.
bool configure_socket(SRTSOCKET sock, const char* role)
{
  // SRTO_LINGER takes a struct linger, not an int; zero disables lingering.
  linger no_linger{};
  if (srt_setsockflag(sock, SRTO_LINGER, &no_linger, sizeof(no_linger)) != 0)
  {
    std::fprintf(stderr, "srt_smoke_test: %s: setting SRTO_LINGER failed: %s\n",
                 role, srt_getlasterror_str());
    return false;
  }
  // On the listener, SRTO_RCVTIMEO also bounds srt_accept().
  if (!set_int_option(sock, SRTO_RCVTIMEO, kTimeoutMs, "SRTO_RCVTIMEO"))
  {
    return false;
  }
  if (!set_int_option(sock, SRTO_SNDTIMEO, kTimeoutMs, "SRTO_SNDTIMEO"))
  {
    return false;
  }
  return set_passphrase(sock, role);
}

bool run_encrypted_roundtrip()
{
  SocketGuard listener_guard;
  listener_guard.sock = srt_create_socket();
  if (listener_guard.sock == SRT_INVALID_SOCK)
  {
    std::fprintf(stderr, "srt_smoke_test: listener: srt_create_socket failed: %s\n",
                 srt_getlasterror_str());
    return false;
  }
  if (!configure_socket(listener_guard.sock, "listener"))
  {
    return false;
  }

  sockaddr_in address{};
  address.sin_family = AF_INET;
  address.sin_port = htons(0); // let the kernel pick a free loopback port
  address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);

  if (srt_bind(listener_guard.sock, reinterpret_cast<sockaddr*>(&address),
               sizeof(address)) == SRT_ERROR)
  {
    std::fprintf(stderr, "srt_smoke_test: listener: srt_bind failed: %s\n",
                 srt_getlasterror_str());
    return false;
  }

  int address_len = sizeof(address);
  if (srt_getsockname(listener_guard.sock, reinterpret_cast<sockaddr*>(&address),
                      &address_len) == SRT_ERROR)
  {
    std::fprintf(stderr, "srt_smoke_test: listener: srt_getsockname failed: %s\n",
                 srt_getlasterror_str());
    return false;
  }

  if (srt_listen(listener_guard.sock, 1) == SRT_ERROR)
  {
    std::fprintf(stderr, "srt_smoke_test: listener: srt_listen failed: %s\n",
                 srt_getlasterror_str());
    return false;
  }

  SocketGuard caller_guard;
  caller_guard.sock = srt_create_socket();
  if (caller_guard.sock == SRT_INVALID_SOCK)
  {
    std::fprintf(stderr, "srt_smoke_test: caller: srt_create_socket failed: %s\n",
                 srt_getlasterror_str());
    return false;
  }
  if (!configure_socket(caller_guard.sock, "caller"))
  {
    return false;
  }
  if (!set_int_option(caller_guard.sock, SRTO_PBKEYLEN, kPbKeyLen, "SRTO_PBKEYLEN"))
  {
    return false;
  }
  if (!set_int_option(caller_guard.sock, SRTO_CONNTIMEO, kTimeoutMs,
                      "SRTO_CONNTIMEO"))
  {
    return false;
  }

  // Accept on a thread so srt_connect and srt_accept proceed concurrently.
  // srt_accept has no timeout of its own, so it runs in a thread and the
  // error state is captured there (SRT errors are thread-local).
  // Capture the listener fd by value: the main thread may close it below
  // before this thread starts running, and reading the guard then would race.
  const SRTSOCKET listener_fd = listener_guard.sock;
  SRTSOCKET accepted_raw = SRT_INVALID_SOCK;
  char accept_error[256] = {};
  std::thread accept_thread([&]() {
    sockaddr_storage peer{};
    int peer_len = sizeof(peer);
    accepted_raw = srt_accept(listener_fd,
                              reinterpret_cast<sockaddr*>(&peer), &peer_len);
    if (accepted_raw == SRT_INVALID_SOCK)
    {
      std::snprintf(accept_error, sizeof(accept_error), "%s",
                    srt_getlasterror_str());
    }
  });

  const bool connected =
      srt_connect(caller_guard.sock, reinterpret_cast<sockaddr*>(&address),
                  sizeof(address)) != SRT_ERROR;
  if (!connected)
  {
    std::fprintf(stderr, "srt_smoke_test: caller: srt_connect failed: %s\n",
                 srt_getlasterror_str());
    // Closing the listener wakes the blocked srt_accept (SRT_ESCLOSED), so the
    // join below cannot wait forever.
    srt_close(listener_guard.sock);
    listener_guard.sock = SRT_INVALID_SOCK;
  }
  accept_thread.join();

  if (!connected)
  {
    if (accepted_raw != SRT_INVALID_SOCK)
    {
      srt_close(accepted_raw);
    }
    return false;
  }
  if (accepted_raw == SRT_INVALID_SOCK)
  {
    std::fprintf(stderr, "srt_smoke_test: listener: srt_accept failed: %s\n",
                 accept_error[0] != '\0' ? accept_error : "unknown error");
    return false;
  }
  SocketGuard accepted_guard;
  accepted_guard.sock = accepted_raw;

  // Prove the handshake actually negotiated encryption, not just that a
  // passphrase was configured.
  int km_state = SRT_KM_S_UNSECURED;
  int km_state_len = sizeof(km_state);
  if (srt_getsockflag(accepted_guard.sock, SRTO_KMSTATE, &km_state,
                      &km_state_len) != 0)
  {
    std::fprintf(stderr, "srt_smoke_test: listener: reading SRTO_KMSTATE failed: %s\n",
                 srt_getlasterror_str());
    return false;
  }
  if (km_state != SRT_KM_S_SECURED)
  {
    std::fprintf(stderr,
                 "srt_smoke_test: listener: SRTO_KMSTATE = %d, want SRT_KM_S_SECURED (%d)\n",
                 km_state, SRT_KM_S_SECURED);
    return false;
  }

  const char message[] = "srt encrypted loopback";
  const int message_len = static_cast<int>(sizeof(message) - 1);
  if (srt_sendmsg(caller_guard.sock, message, message_len, -1, 0) != message_len)
  {
    std::fprintf(stderr, "srt_smoke_test: caller: srt_sendmsg failed: %s\n",
                 srt_getlasterror_str());
    return false;
  }

  // SRT requires the receive buffer to hold a full packet (>= 1316).
  char received[1500] = {};
  const int received_len =
      srt_recvmsg(accepted_guard.sock, received, sizeof(received));
  if (received_len != message_len ||
      std::memcmp(received, message, static_cast<size_t>(message_len)) != 0)
  {
    std::fprintf(stderr,
                 "srt_smoke_test: listener: encrypted payload mismatch "
                 "(sent %d bytes, received %d): %s\n",
                 message_len, received_len, srt_getlasterror_str());
    return false;
  }

  return true;
}

} // namespace

int main()
{
  if (SRT_VERSION_MAJOR != 1)
  {
    std::fprintf(stderr, "srt_smoke_test: SRT_VERSION_MAJOR = %d, want 1\n",
                 SRT_VERSION_MAJOR);
    return 1;
  }

  if (0 != srt_startup())
  {
    std::fprintf(stderr, "srt_smoke_test: srt_startup failed\n");
    return 1;
  }

  const int version = srt_getversion();
  if (version != SRT_VERSION_VALUE)
  {
    std::fprintf(stderr,
                 "srt_smoke_test: srt_getversion() = 0x%x, SRT_VERSION_VALUE = "
                 "0x%x\n",
                 version, SRT_VERSION_VALUE);
    srt_cleanup();
    return 1;
  }

  if (!run_encrypted_roundtrip())
  {
    srt_cleanup();
    return 1;
  }

  if (0 != srt_cleanup())
  {
    std::fprintf(stderr, "srt_smoke_test: srt_cleanup failed\n");
    return 1;
  }

  std::printf("srt_smoke_test: PASS: version %s (0x%x) startup/cleanup and "
              "encrypted loopback round trip\n",
              SRT_VERSION_STRING, version);
  return 0;
}
