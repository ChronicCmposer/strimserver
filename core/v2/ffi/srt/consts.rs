//! ABI constants from the pinned libsrt 1.5.7 headers.
//!
//! These values are transcribed from `srtcore/srt.h` in the libsrt 1.5.7
//! archive pinned by `MODULE.bazel` (sha256
//! `017cd1e437ef2073a4dd10ddf7b55e86bc3d6ebac0393d13bd22f6a57055d32b`).
//! `consts_probe.c` includes the real header and prints the same names, so a
//! test can compare the Rust declarations against the linked ABI. No bindgen is
//! involved.

use core::ffi::c_int;

use super::{SRT_SOCKOPT, SRT_TRANSTYPE};

// Transmission types (`enum SRT_TRANSTYPE`).
pub const SRTT_LIVE: SRT_TRANSTYPE = 0;
pub const SRTT_FILE: SRT_TRANSTYPE = 1;
pub const SRTT_INVALID: SRT_TRANSTYPE = 2;

// Socket options (`enum SRT_SOCKOPT`).
pub const SRTO_MSS: SRT_SOCKOPT = 0;
pub const SRTO_SNDSYN: SRT_SOCKOPT = 1;
pub const SRTO_RCVSYN: SRT_SOCKOPT = 2;
pub const SRTO_ISN: SRT_SOCKOPT = 3;
pub const SRTO_FC: SRT_SOCKOPT = 4;
pub const SRTO_SNDBUF: SRT_SOCKOPT = 5;
pub const SRTO_RCVBUF: SRT_SOCKOPT = 6;
pub const SRTO_LINGER: SRT_SOCKOPT = 7;
pub const SRTO_UDP_SNDBUF: SRT_SOCKOPT = 8;
pub const SRTO_UDP_RCVBUF: SRT_SOCKOPT = 9;
pub const SRTO_RENDEZVOUS: SRT_SOCKOPT = 12;
pub const SRTO_SNDTIMEO: SRT_SOCKOPT = 13;
pub const SRTO_RCVTIMEO: SRT_SOCKOPT = 14;
pub const SRTO_REUSEADDR: SRT_SOCKOPT = 15;
pub const SRTO_MAXBW: SRT_SOCKOPT = 16;
pub const SRTO_STATE: SRT_SOCKOPT = 17;
pub const SRTO_EVENT: SRT_SOCKOPT = 18;
pub const SRTO_SNDDATA: SRT_SOCKOPT = 19;
pub const SRTO_RCVDATA: SRT_SOCKOPT = 20;
pub const SRTO_SENDER: SRT_SOCKOPT = 21;
pub const SRTO_TSBPDMODE: SRT_SOCKOPT = 22;
pub const SRTO_LATENCY: SRT_SOCKOPT = 23;
pub const SRTO_INPUTBW: SRT_SOCKOPT = 24;
pub const SRTO_OHEADBW: SRT_SOCKOPT = 25;
pub const SRTO_PASSPHRASE: SRT_SOCKOPT = 26;
pub const SRTO_PBKEYLEN: SRT_SOCKOPT = 27;
pub const SRTO_KMSTATE: SRT_SOCKOPT = 28;
pub const SRTO_IPTTL: SRT_SOCKOPT = 29;
pub const SRTO_IPTOS: SRT_SOCKOPT = 30;
pub const SRTO_TLPKTDROP: SRT_SOCKOPT = 31;
pub const SRTO_SNDDROPDELAY: SRT_SOCKOPT = 32;
pub const SRTO_NAKREPORT: SRT_SOCKOPT = 33;
pub const SRTO_VERSION: SRT_SOCKOPT = 34;
pub const SRTO_PEERVERSION: SRT_SOCKOPT = 35;
pub const SRTO_CONNTIMEO: SRT_SOCKOPT = 36;
pub const SRTO_DRIFTTRACER: SRT_SOCKOPT = 37;
pub const SRTO_MININPUTBW: SRT_SOCKOPT = 38;
pub const SRTO_SNDKMSTATE: SRT_SOCKOPT = 40;
pub const SRTO_RCVKMSTATE: SRT_SOCKOPT = 41;
pub const SRTO_LOSSMAXTTL: SRT_SOCKOPT = 42;
pub const SRTO_RCVLATENCY: SRT_SOCKOPT = 43;
pub const SRTO_PEERLATENCY: SRT_SOCKOPT = 44;
pub const SRTO_MINVERSION: SRT_SOCKOPT = 45;
pub const SRTO_STREAMID: SRT_SOCKOPT = 46;
pub const SRTO_CONGESTION: SRT_SOCKOPT = 47;
pub const SRTO_MESSAGEAPI: SRT_SOCKOPT = 48;
pub const SRTO_PAYLOADSIZE: SRT_SOCKOPT = 49;
pub const SRTO_TRANSTYPE: SRT_SOCKOPT = 50;
pub const SRTO_KMREFRESHRATE: SRT_SOCKOPT = 51;
pub const SRTO_KMPREANNOUNCE: SRT_SOCKOPT = 52;
pub const SRTO_ENFORCEDENCRYPTION: SRT_SOCKOPT = 53;
pub const SRTO_IPV6ONLY: SRT_SOCKOPT = 54;
pub const SRTO_PEERIDLETIMEO: SRT_SOCKOPT = 55;
pub const SRTO_BINDTODEVICE: SRT_SOCKOPT = 56;
pub const SRTO_GROUPCONNECT: SRT_SOCKOPT = 57;
pub const SRTO_GROUPMINSTABLETIMEO: SRT_SOCKOPT = 58;
pub const SRTO_GROUPTYPE: SRT_SOCKOPT = 59;
pub const SRTO_PACKETFILTER: SRT_SOCKOPT = 60;
pub const SRTO_RETRANSMITALGO: SRT_SOCKOPT = 61;

// Epoll readiness flags (`enum SRT_EPOLL_OPT`). These intentionally match
// `<sys/epoll.h>` for IN/OUT/ERR/ET so accidentally mixing the two is harmless.
pub const SRT_EPOLL_OPT_NONE: c_int = 0x0;
pub const SRT_EPOLL_IN: c_int = 0x1;
pub const SRT_EPOLL_OUT: c_int = 0x4;
pub const SRT_EPOLL_ERR: c_int = 0x8;
pub const SRT_EPOLL_CONNECT: c_int = SRT_EPOLL_OUT;
pub const SRT_EPOLL_ACCEPT: c_int = SRT_EPOLL_IN;
pub const SRT_EPOLL_UPDATE: c_int = 0x10;
pub const SRT_EPOLL_ET: c_int = 1_i32 << 31;

// Error codes (`enum SRT_ERRNO`). Values are `1000 * major + minor` per the
// `SRT_EMJ`/`SRT_EMN` macros in `srt.h`.
pub const SRT_EUNKNOWN: c_int = -1;
pub const SRT_SUCCESS: c_int = 0;

pub const SRT_ECONNSETUP: c_int = 1000;
pub const SRT_ENOSERVER: c_int = 1001;
pub const SRT_ECONNREJ: c_int = 1002;
pub const SRT_ESOCKFAIL: c_int = 1003;
pub const SRT_ESECFAIL: c_int = 1004;
pub const SRT_ESCLOSED: c_int = 1005;

pub const SRT_ECONNFAIL: c_int = 2000;
pub const SRT_ECONNLOST: c_int = 2001;
pub const SRT_ENOCONN: c_int = 2002;

pub const SRT_ERESOURCE: c_int = 3000;
pub const SRT_ETHREAD: c_int = 3001;
pub const SRT_ENOBUF: c_int = 3002;
pub const SRT_ESYSOBJ: c_int = 3003;

pub const SRT_EFILE: c_int = 4000;
pub const SRT_EINVRDOFF: c_int = 4001;
pub const SRT_ERDPERM: c_int = 4002;
pub const SRT_EINVWROFF: c_int = 4003;
pub const SRT_EWRPERM: c_int = 4004;

pub const SRT_EINVOP: c_int = 5000;
pub const SRT_EBOUNDSOCK: c_int = 5001;
pub const SRT_ECONNSOCK: c_int = 5002;
pub const SRT_EINVPARAM: c_int = 5003;
pub const SRT_EINVSOCK: c_int = 5004;
pub const SRT_EUNBOUNDSOCK: c_int = 5005;
pub const SRT_ENOLISTEN: c_int = 5006;
pub const SRT_ERDVNOSERV: c_int = 5007;
pub const SRT_ERDVUNBOUND: c_int = 5008;
pub const SRT_EINVALMSGAPI: c_int = 5009;
pub const SRT_EINVALBUFFERAPI: c_int = 5010;
pub const SRT_EDUPLISTEN: c_int = 5011;
pub const SRT_ELARGEMSG: c_int = 5012;
pub const SRT_EINVPOLLID: c_int = 5013;
pub const SRT_EPOLLEMPTY: c_int = 5014;
pub const SRT_EBINDCONFLICT: c_int = 5015;

pub const SRT_EASYNCFAIL: c_int = 6000;
pub const SRT_EASYNCSND: c_int = 6001;
pub const SRT_EASYNCRCV: c_int = 6002;
pub const SRT_ETIMEOUT: c_int = 6003;
pub const SRT_ECONGEST: c_int = 6004;

pub const SRT_EPEERERR: c_int = 7000;
