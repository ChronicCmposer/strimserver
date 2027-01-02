use std::fmt;
use std::io;
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::os::fd::{FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InterfaceKind {
    Ethernet,
    Wifi,
    Loopback,
    Helper,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InterfaceDescriptor {
    pub name: String,
    pub kind: InterfaceKind,
    pub up: bool,
    pub addresses: Vec<IpAddr>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressSelection {
    pub interface: String,
    pub address: IpAddr,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InterfaceError {
    InvalidRequested(String),
    Missing(String),
    Unsupported(String),
    Down(String),
    NoAddress(String),
    NoEligibleInterface,
}

impl fmt::Display for InterfaceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidRequested(name) => {
                write!(f, "egress_interface is invalid: {name:?}")
            }
            Self::Missing(name) => write!(f, "egress_interface {name} does not exist"),
            Self::Unsupported(name) => {
                write!(f, "egress_interface {name} is a loopback or helper interface")
            }
            Self::Down(name) => write!(f, "egress_interface {name} is not up"),
            Self::NoAddress(name) => {
                write!(f, "egress_interface {name} has no usable address")
            }
            Self::NoEligibleInterface => f.write_str(
                "no eligible up egress interface with a usable address was found",
            ),
        }
    }
}

impl std::error::Error for InterfaceError {}

pub trait EgressSource: Send {
    fn list(&mut self) -> Result<Vec<InterfaceDescriptor>, String>;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressRefresh {
    pub selection: EgressSelection,
    pub changed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EgressTracker {
    requested: String,
    current: Option<EgressSelection>,
}

impl EgressTracker {
    pub fn new(requested: impl Into<String>) -> Self {
        Self {
            requested: requested.into(),
            current: None,
        }
    }

    pub fn refresh(
        &mut self,
        interfaces: &[InterfaceDescriptor],
    ) -> Result<EgressRefresh, InterfaceError> {
        let selection = select_egress_interface(&self.requested, interfaces)?;
        let changed = self.current.as_ref() != Some(&selection);
        self.current = Some(selection.clone());
        Ok(EgressRefresh { selection, changed })
    }
}

pub fn resolve_target_address(
    host: &str,
    port: u16,
    local: IpAddr,
) -> io::Result<SocketAddr> {
    let want_v4 = local.is_ipv4();
    let mut addresses = (host, port).to_socket_addrs()?;
    addresses.find(|address| address.is_ipv4() == want_v4).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            format!(
                "{host} has no address matching {}",
                if want_v4 { "IPv4" } else { "IPv6" }
            ),
        )
    })
}

pub fn bind_udp_socket(selection: &EgressSelection) -> io::Result<UdpSocket> {
    UdpSocket::bind(SocketAddr::new(selection.address, 0))
}

pub fn connect_tcp_socket(
    selection: &EgressSelection,
    target: SocketAddr,
    timeout: Duration,
    cancel: &AtomicBool,
) -> io::Result<TcpStream> {
    if cancel.load(Ordering::Acquire) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "connection cancelled"));
    }
    if selection.address.is_ipv4() != target.is_ipv4() {
        return Err(io::Error::new(
            io::ErrorKind::AddrNotAvailable,
            "egress interface address family does not match target",
        ));
    }
    let domain = if target.is_ipv4() {
        libc::AF_INET
    } else {
        libc::AF_INET6
    };
    let fd = unsafe { libc::socket(domain, libc::SOCK_STREAM, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    let owned = unsafe { OwnedFd::from_raw_fd(fd) };
    let local = sockaddr_for(selection.address, 0)?;
    let bind_rc = unsafe {
        libc::bind(
            fd,
            &local.storage as *const libc::sockaddr_storage as *const libc::sockaddr,
            local.len,
        )
    };
    if bind_rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let remote = sockaddr_for(target.ip(), target.port())?;
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL, 0) };
    if flags < 0 {
        return Err(io::Error::last_os_error());
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let connect_rc = unsafe {
        libc::connect(
            fd,
            &remote.storage as *const libc::sockaddr_storage as *const libc::sockaddr,
            remote.len,
        )
    };
    if connect_rc != 0 {
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::WouldBlock && error.raw_os_error() != Some(libc::EINPROGRESS) {
            return Err(error);
        }
        let mut poll_fd = libc::pollfd {
            fd,
            events: libc::POLLOUT,
            revents: 0,
        };
        let deadline = Instant::now() + timeout;
        loop {
            if cancel.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "connection cancelled"));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "timed out connecting controller",
                ));
            }
            let slice = remaining.min(Duration::from_millis(25));
            let timeout_ms = i32::try_from(slice.as_millis()).unwrap_or(i32::MAX).max(1);
            let rc = unsafe { libc::poll(&mut poll_fd, 1, timeout_ms) };
            if rc < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(error);
            }
            if rc > 0 {
                break;
            }
        }
        let mut code: libc::c_int = 0;
        let mut length = std::mem::size_of::<libc::c_int>() as libc::socklen_t;
        let rc = unsafe {
            libc::getsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_ERROR,
                &mut code as *mut libc::c_int as *mut libc::c_void,
                &mut length,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        if code != 0 {
            return Err(io::Error::from_raw_os_error(code));
        }
    }
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags) } < 0 {
        return Err(io::Error::last_os_error());
    }
    let stream = unsafe { TcpStream::from_raw_fd(std::os::fd::IntoRawFd::into_raw_fd(owned)) };
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

struct SockAddr {
    storage: libc::sockaddr_storage,
    len: libc::socklen_t,
}

fn sockaddr_for(address: IpAddr, port: u16) -> io::Result<SockAddr> {
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    match address {
        IpAddr::V4(ip) => {
            let mut raw: libc::sockaddr_in = unsafe { std::mem::zeroed() };
            raw.sin_family = libc::AF_INET as libc::sa_family_t;
            raw.sin_port = port.to_be();
            raw.sin_addr.s_addr = u32::from_ne_bytes(ip.octets());
            #[cfg(target_os = "macos")]
            {
                raw.sin_len = std::mem::size_of::<libc::sockaddr_in>() as u8;
            }
            let len = std::mem::size_of::<libc::sockaddr_in>();
            unsafe {
                std::ptr::copy_nonoverlapping(
                    &raw as *const libc::sockaddr_in as *const u8,
                    &mut storage as *mut libc::sockaddr_storage as *mut u8,
                    len,
                );
            }
            Ok(SockAddr {
                storage,
                len: len as libc::socklen_t,
            })
        }
        IpAddr::V6(ip) => {
            let mut raw: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            raw.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            raw.sin6_port = port.to_be();
            raw.sin6_addr.s6_addr = ip.octets();
            #[cfg(target_os = "macos")]
            {
                raw.sin6_len = std::mem::size_of::<libc::sockaddr_in6>() as u8;
            }
            let len = std::mem::size_of::<libc::sockaddr_in6>();
            unsafe {
                std::ptr::copy_nonoverlapping(
                    &raw as *const libc::sockaddr_in6 as *const u8,
                    &mut storage as *mut libc::sockaddr_storage as *mut u8,
                    len,
                );
            }
            Ok(SockAddr {
                storage,
                len: len as libc::socklen_t,
            })
        }
    }
}

pub fn select_egress_interface(
    requested: &str,
    interfaces: &[InterfaceDescriptor],
) -> Result<EgressSelection, InterfaceError> {
    let requested = requested.trim();
    if requested.is_empty() {
        return Err(InterfaceError::InvalidRequested(requested.to_owned()));
    }
    if requested.eq_ignore_ascii_case("auto") {
        return select_auto(interfaces);
    }
    let Some(interface) = interfaces.iter().find(|entry| entry.name == requested) else {
        return Err(InterfaceError::Missing(requested.to_owned()));
    };
    if matches!(
        interface.kind,
        InterfaceKind::Loopback | InterfaceKind::Helper
    ) {
        return Err(InterfaceError::Unsupported(requested.to_owned()));
    }
    if !interface.up {
        return Err(InterfaceError::Down(requested.to_owned()));
    }
    let Some(address) = usable_address(&interface.addresses) else {
        return Err(InterfaceError::NoAddress(requested.to_owned()));
    };
    Ok(EgressSelection {
        interface: interface.name.clone(),
        address,
    })
}

fn select_auto(interfaces: &[InterfaceDescriptor]) -> Result<EgressSelection, InterfaceError> {
    for rank in [0u8, 1, 2] {
        for interface in interfaces {
            if interface_rank(interface.kind) != Some(rank) || !interface.up {
                continue;
            }
            if let Some(address) = usable_address(&interface.addresses) {
                return Ok(EgressSelection {
                    interface: interface.name.clone(),
                    address,
                });
            }
        }
    }
    Err(InterfaceError::NoEligibleInterface)
}

fn interface_rank(kind: InterfaceKind) -> Option<u8> {
    match kind {
        InterfaceKind::Ethernet => Some(0),
        InterfaceKind::Wifi => Some(1),
        InterfaceKind::Other => Some(2),
        InterfaceKind::Loopback | InterfaceKind::Helper => None,
    }
}

fn usable_address(addresses: &[IpAddr]) -> Option<IpAddr> {
    let mut ipv6 = None;
    for address in addresses {
        match address {
            IpAddr::V4(v4)
                if !v4.is_loopback() && !v4.is_unspecified() && !v4.is_link_local() =>
            {
                return Some(IpAddr::V4(*v4));
            }
            IpAddr::V6(v6)
                if !v6.is_loopback()
                    && !v6.is_unspecified()
                    && (v6.segments()[0] & 0xffc0) != 0xfe80 =>
            {
                if ipv6.is_none() {
                    ipv6 = Some(IpAddr::V6(*v6));
                }
            }
            _ => {}
        }
    }
    ipv6
}

#[cfg(target_os = "macos")]
mod system {
    use std::collections::BTreeMap;
    use std::ffi::{CStr, c_char, c_int, c_uint, c_ulong, c_void};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::ptr;

    use super::{EgressSource, InterfaceDescriptor, InterfaceError, InterfaceKind};

    const AF_INET: c_int = 2;
    const AF_INET6: c_int = 30;
    const SOCK_DGRAM: c_int = 2;
    const IFF_UP: c_uint = 0x1;
    const IFF_LOOPBACK: c_uint = 0x8;
    const IFM_ETHER: c_int = 0x20;
    const IFM_IEEE80211: c_int = 0x80;
    const IFM_NMASK: c_int = 0xe0;
    const SIOCGIFMEDIA: c_ulong = 0xc030_6938;

    #[repr(C)]
    struct IfAddrs {
        ifa_next: *mut IfAddrs,
        ifa_name: *mut c_char,
        ifa_flags: c_uint,
        ifa_addr: *mut SockAddr,
        ifa_netmask: *mut SockAddr,
        ifa_dstaddr: *mut SockAddr,
        ifa_data: *mut c_void,
    }

    #[repr(C)]
    struct SockAddr {
        sa_len: u8,
        sa_family: u8,
        sa_data: [u8; 14],
    }

    #[repr(C)]
    struct SockAddrIn {
        sin_len: u8,
        sin_family: u8,
        sin_port: [u8; 2],
        sin_addr: [u8; 4],
        sin_zero: [u8; 8],
    }

    #[repr(C)]
    struct SockAddrIn6 {
        sin6_len: u8,
        sin6_family: u8,
        sin6_port: [u8; 2],
        sin6_flowinfo: u32,
        sin6_addr: [u8; 16],
        sin6_scope_id: u32,
    }

    #[repr(C)]
    struct IfMediaReq {
        ifm_name: [c_char; 16],
        ifm_current: c_int,
        ifm_mask: c_int,
        ifm_status: c_int,
        ifm_active: c_int,
        ifm_count: c_int,
        ifm_ulist: *mut c_int,
    }

    unsafe extern "C" {
        fn getifaddrs(ifap: *mut *mut IfAddrs) -> c_int;
        fn freeifaddrs(ifa: *mut IfAddrs);
        fn socket(domain: c_int, socket_type: c_int, protocol: c_int) -> c_int;
        fn ioctl(fd: c_int, request: c_ulong, arg: *mut IfMediaReq) -> c_int;
        fn close(fd: c_int) -> c_int;
    }

    struct Collected {
        flags: c_uint,
        addresses: Vec<IpAddr>,
    }

    pub(super) fn list_system_interfaces() -> Result<Vec<InterfaceDescriptor>, InterfaceError> {
        let mut head: *mut IfAddrs = ptr::null_mut();
        let rc = unsafe { getifaddrs(&mut head) };
        if rc != 0 {
            return Err(InterfaceError::NoEligibleInterface);
        }
        let mut collected: BTreeMap<String, Collected> = BTreeMap::new();
        let mut cursor = head;
        while !cursor.is_null() {
            let entry = unsafe { &*cursor };
            if !entry.ifa_name.is_null() {
                let name = unsafe { CStr::from_ptr(entry.ifa_name) }
                    .to_string_lossy()
                    .into_owned();
                let item = collected.entry(name).or_insert_with(|| Collected {
                    flags: 0,
                    addresses: Vec::new(),
                });
                item.flags |= entry.ifa_flags;
                if !entry.ifa_addr.is_null() {
                    if let Some(address) = address_from(entry.ifa_addr) {
                        if !item.addresses.contains(&address) {
                            item.addresses.push(address);
                        }
                    }
                }
            }
            cursor = entry.ifa_next;
        }
        unsafe { freeifaddrs(head) };
        let media_fd = unsafe { socket(AF_INET, SOCK_DGRAM, 0) };
        let mut interfaces = Vec::with_capacity(collected.len());
        for (name, item) in collected {
            let kind = classify(&name, item.flags, media_fd);
            interfaces.push(InterfaceDescriptor {
                name,
                kind,
                up: item.flags & IFF_UP != 0,
                addresses: item.addresses,
            });
        }
        if media_fd >= 0 {
            unsafe { close(media_fd) };
        }
        Ok(interfaces)
    }

    fn address_from(address: *mut SockAddr) -> Option<IpAddr> {
        let family = unsafe { (*address).sa_family };
        match c_int::from(family) {
            AF_INET => {
                let raw = unsafe { &*(address as *const SockAddrIn) };
                Some(IpAddr::V4(Ipv4Addr::from(raw.sin_addr)))
            }
            AF_INET6 => {
                let raw = unsafe { &*(address as *const SockAddrIn6) };
                Some(IpAddr::V6(Ipv6Addr::from(raw.sin6_addr)))
            }
            _ => None,
        }
    }

    fn classify(name: &str, flags: c_uint, fd: c_int) -> InterfaceKind {
        if flags & IFF_LOOPBACK != 0 || name == "lo0" {
            return InterfaceKind::Loopback;
        }
        if is_helper_name(name) {
            return InterfaceKind::Helper;
        }
        if is_en_interface(name) {
            return media_kind(name, fd).unwrap_or(InterfaceKind::Other);
        }
        InterfaceKind::Other
    }

    fn is_helper_name(name: &str) -> bool {
        ["awdl", "llw", "anpi", "ap", "p2p"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
    }

    fn is_en_interface(name: &str) -> bool {
        name.len() > 2
            && name.starts_with("en")
            && name[2..].chars().all(|ch| ch.is_ascii_digit())
    }

    fn media_kind(name: &str, fd: c_int) -> Option<InterfaceKind> {
        if fd < 0 {
            return None;
        }
        let mut request = IfMediaReq {
            ifm_name: [0; 16],
            ifm_current: 0,
            ifm_mask: 0,
            ifm_status: 0,
            ifm_active: 0,
            ifm_count: 0,
            ifm_ulist: ptr::null_mut(),
        };
        for (index, byte) in name.as_bytes().iter().take(15).enumerate() {
            request.ifm_name[index] = *byte as c_char;
        }
        let rc = unsafe { ioctl(fd, SIOCGIFMEDIA, &mut request) };
        if rc != 0 {
            return None;
        }
        match request.ifm_active & IFM_NMASK {
            IFM_ETHER => Some(InterfaceKind::Ethernet),
            IFM_IEEE80211 => Some(InterfaceKind::Wifi),
            _ => Some(InterfaceKind::Other),
        }
    }

    pub struct SystemEgressSource;

    impl SystemEgressSource {
        pub fn new() -> Self {
            Self
        }
    }

    impl EgressSource for SystemEgressSource {
        fn list(&mut self) -> Result<Vec<InterfaceDescriptor>, String> {
            list_system_interfaces().map_err(|error| error.to_string())
        }
    }
}

#[cfg(target_os = "macos")]
pub use system::SystemEgressSource;
