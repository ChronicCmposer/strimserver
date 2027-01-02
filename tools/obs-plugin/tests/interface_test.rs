use std::net::IpAddr;

use strimserver_obs::interface::*;

fn ip(text: &str) -> IpAddr {
    text.parse().expect("ip")
}

fn iface(name: &str, kind: InterfaceKind, up: bool, addresses: &[&str]) -> InterfaceDescriptor {
    InterfaceDescriptor {
        name: name.to_owned(),
        kind,
        up,
        addresses: addresses.iter().map(|addr| ip(addr)).collect(),
    }
}

#[test]
fn explicit_interface_returns_first_usable_address() {
    let interfaces = vec![
        iface(
            "en0",
            InterfaceKind::Ethernet,
            true,
            &["fe80::1", "192.168.1.20"],
        ),
    ];
    let selection = select_egress_interface("en0", &interfaces).expect("en0");
    assert_eq!(selection.interface, "en0");
    assert_eq!(selection.address, ip("192.168.1.20"));
}

#[test]
fn explicit_interface_failures_are_distinct() {
    let interfaces = vec![
        iface("lo0", InterfaceKind::Loopback, true, &["127.0.0.1"]),
        iface("awdl0", InterfaceKind::Helper, true, &["192.168.1.30"]),
        iface("en1", InterfaceKind::Ethernet, false, &["10.0.0.5"]),
        iface("en2", InterfaceKind::Ethernet, true, &["fe80::2", "169.254.1.2"]),
    ];
    assert_eq!(
        select_egress_interface("en9", &interfaces),
        Err(InterfaceError::Missing("en9".to_owned()))
    );
    assert_eq!(
        select_egress_interface("lo0", &interfaces),
        Err(InterfaceError::Unsupported("lo0".to_owned()))
    );
    assert_eq!(
        select_egress_interface("awdl0", &interfaces),
        Err(InterfaceError::Unsupported("awdl0".to_owned()))
    );
    assert_eq!(
        select_egress_interface("en1", &interfaces),
        Err(InterfaceError::Down("en1".to_owned()))
    );
    assert_eq!(
        select_egress_interface("en2", &interfaces),
        Err(InterfaceError::NoAddress("en2".to_owned()))
    );
    assert!(matches!(
        select_egress_interface("   ", &interfaces),
        Err(InterfaceError::InvalidRequested(_))
    ));
}

#[test]
fn auto_prefers_up_ethernet_over_wifi_and_skips_helpers() {
    let interfaces = vec![
        iface("lo0", InterfaceKind::Loopback, true, &["127.0.0.1"]),
        iface("awdl0", InterfaceKind::Helper, true, &["192.168.9.9"]),
        iface("en0", InterfaceKind::Wifi, true, &["192.168.1.50"]),
        iface("en5", InterfaceKind::Ethernet, false, &["10.0.0.9"]),
        iface("en6", InterfaceKind::Ethernet, true, &["10.0.0.10"]),
    ];
    let selection = select_egress_interface("auto", &interfaces).expect("auto");
    assert_eq!(selection.interface, "en6");
    assert_eq!(selection.address, ip("10.0.0.10"));
}

#[test]
fn auto_falls_back_to_wifi_or_other_when_ethernet_unavailable() {
    let wifi = vec![
        iface("en0", InterfaceKind::Wifi, true, &["192.168.1.50"]),
        iface("en1", InterfaceKind::Ethernet, true, &["169.254.3.3"]),
    ];
    let selection = select_egress_interface("AUTO", &wifi).expect("wifi");
    assert_eq!(selection.interface, "en0");

    let other = vec![
        iface("utun0", InterfaceKind::Other, true, &["100.64.0.2"]),
    ];
    let selection = select_egress_interface("auto", &other).expect("other");
    assert_eq!(selection.interface, "utun0");

    let none = vec![
        iface("lo0", InterfaceKind::Loopback, true, &["127.0.0.1"]),
        iface("awdl0", InterfaceKind::Helper, true, &["192.168.1.90"]),
        iface("en1", InterfaceKind::Ethernet, false, &["10.0.0.5"]),
    ];
    assert_eq!(
        select_egress_interface("auto", &none),
        Err(InterfaceError::NoEligibleInterface)
    );
}

#[test]
fn auto_prefers_ipv4_but_uses_global_ipv6_when_only_available() {
    let interfaces = vec![iface(
        "en0",
        InterfaceKind::Ethernet,
        true,
        &["fe80::1", "2001:db8::5"],
    )];
    let selection = select_egress_interface("auto", &interfaces).expect("v6");
    assert_eq!(selection.address, ip("2001:db8::5"));
}
