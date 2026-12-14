#![allow(non_camel_case_types)]

pub mod avio;
pub mod consts;
pub mod session;

pub use avio::{RawAvio, SrtAvio};
pub use consts::*;
pub use session::{SrtAccept, SrtError, SrtListener, SrtRead, SrtSession};

use core::ffi::{c_char, c_int, c_void};
use core::net::SocketAddrV4;

pub type SRTSOCKET = c_int;

pub type SRT_SOCKOPT = c_int;

pub type SRT_TRANSTYPE = c_int;

pub type SYSSOCKET = c_int;

pub const SRT_INVALID_SOCK: SRTSOCKET = -1;

pub const SRT_ERROR: c_int = -1;

pub const AF_INET: c_int = 2;

pub type sa_family_t = u16;
pub type in_port_t = u16;
pub type in_addr_t = u32;

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct sockaddr {
    pub sa_family: sa_family_t,
    pub sa_data: [c_char; 14],
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct in_addr {
    pub s_addr: in_addr_t,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct sockaddr_in {
    pub sin_family: sa_family_t,
    pub sin_port: in_port_t,
    pub sin_addr: in_addr,
    pub sin_zero: [u8; 8],
}

impl sockaddr_in {
    pub fn from_socket_addr(addr: SocketAddrV4) -> Self {
        Self {
            sin_family: AF_INET as sa_family_t,
            sin_port: addr.port().to_be(),
            sin_addr: in_addr {
                s_addr: u32::from(*addr.ip()).to_be(),
            },
            sin_zero: [0; 8],
        }
    }
}

#[repr(C)]
pub struct SRT_SOCKGROUPDATA {
    _private: [u8; 0],
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct SRT_MSGCTRL {
    pub flags: c_int,
    pub msgttl: c_int,
    pub inorder: c_int,
    pub boundary: c_int,
    pub srctime: i64,
    pub pktseq: i32,
    pub msgno: i32,
    pub grpdata: *mut SRT_SOCKGROUPDATA,
    pub grpdata_size: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SrtStats {
    pub ms_rtt: f64,
    pub mbps_bandwidth: f64,
    pub mbps_recv_rate: f64,
    pub pkt_flight_size: i32,
    pub byte_avail_rcv_buf: i32,
    pub byte_rcv_buf: i32,
    pub ms_rcv_buf: i32,
    pub ms_rcv_tsbpd_delay: i32,
    pub pkt_recv_total: i64,
    pub pkt_rcv_loss_total: i32,
    pub pkt_retrans_total: i32,
    pub byte_recv_total: u64,
    pub byte_rcv_loss_total: u64,
}

unsafe extern "C" {
    pub fn strim_srt_stats(socket: SRTSOCKET, out: *mut SrtStats) -> c_int;

    pub fn srt_startup() -> c_int;
    pub fn srt_cleanup() -> c_int;
    pub fn srt_getlasterror(errno_loc: *mut c_int) -> c_int;
    pub fn srt_getlasterror_str() -> *const c_char;
    pub fn srt_setloglevel(ll: c_int);

    pub fn srt_create_socket() -> SRTSOCKET;
    pub fn srt_bind(u: SRTSOCKET, name: *const sockaddr, namelen: c_int) -> c_int;
    pub fn srt_connect(u: SRTSOCKET, name: *const sockaddr, namelen: c_int) -> c_int;
    pub fn srt_listen(u: SRTSOCKET, backlog: c_int) -> c_int;
    pub fn srt_accept(u: SRTSOCKET, addr: *mut sockaddr, addrlen: *mut c_int) -> SRTSOCKET;
    pub fn srt_close(u: SRTSOCKET) -> c_int;
    pub fn srt_setsockflag(
        u: SRTSOCKET,
        opt: SRT_SOCKOPT,
        optval: *const c_void,
        optlen: c_int,
    ) -> c_int;
    pub fn srt_getsockflag(
        u: SRTSOCKET,
        opt: SRT_SOCKOPT,
        optval: *mut c_void,
        optlen: *mut c_int,
    ) -> c_int;
    pub fn srt_recvmsg2(
        u: SRTSOCKET,
        buf: *mut c_char,
        len: c_int,
        mctrl: *mut SRT_MSGCTRL,
    ) -> c_int;
    pub fn srt_sendmsg2(
        u: SRTSOCKET,
        buf: *const c_char,
        len: c_int,
        mctrl: *mut SRT_MSGCTRL,
    ) -> c_int;
    pub fn srt_getpeername(
        u: SRTSOCKET,
        name: *mut sockaddr,
        namelen: *mut c_int,
    ) -> c_int;
    pub fn srt_getsockname(
        u: SRTSOCKET,
        name: *mut sockaddr,
        namelen: *mut c_int,
    ) -> c_int;

    pub fn srt_epoll_create() -> c_int;
    pub fn srt_epoll_add_usock(eid: c_int, u: SRTSOCKET, events: *const c_int) -> c_int;
    pub fn srt_epoll_wait(
        eid: c_int,
        readfds: *mut SRTSOCKET,
        rnum: *mut c_int,
        writefds: *mut SRTSOCKET,
        wnum: *mut c_int,
        ms_timeout: i64,
        lrfds: *mut SYSSOCKET,
        lrnum: *mut c_int,
        lwfds: *mut SYSSOCKET,
        lwnum: *mut c_int,
    ) -> c_int;
    pub fn srt_epoll_release(eid: c_int) -> c_int;
}

#[cfg(test)]
mod tests {
    use super::SrtStats;

    #[test]
    fn retransmit_field_is_named_sender_side() {
        let stats = SrtStats {
            pkt_retrans_total: 3,
            ..SrtStats::default()
        };
        assert_eq!(stats.pkt_retrans_total, 3);
        let _ = (
            stats.pkt_recv_total,
            stats.pkt_rcv_loss_total,
            stats.byte_rcv_loss_total,
        );
    }
}
