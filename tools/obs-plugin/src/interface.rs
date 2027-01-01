use std::fmt;
use std::net::IpAddr;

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
