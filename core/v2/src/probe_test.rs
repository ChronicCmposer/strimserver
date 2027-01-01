use super::*;

#[test]
fn rate_limiter_enforces_burst_and_refills_over_time() {
    let start = Instant::now();
    let mut limiter = RateLimiter::new(2, 1, 8);
    let source = IpAddr::from([127, 0, 0, 1]);
    assert!(limiter.allow(source, start));
    assert!(limiter.allow(source, start));
    assert!(!limiter.allow(source, start));
    assert!(limiter.allow(source, start + Duration::from_secs(1)));
    assert!(!limiter.allow(source, start + Duration::from_secs(1)));
    assert!(limiter.allow(source, start + Duration::from_secs(4)));
    assert!(limiter.allow(source, start + Duration::from_secs(4)));
    assert!(!limiter.allow(source, start + Duration::from_secs(4)));
}

#[test]
fn rate_limiter_isolates_sources_and_bounds_tracking() {
    let start = Instant::now();
    let mut limiter = RateLimiter::new(1, 0, 1);
    let first = IpAddr::from([127, 0, 0, 1]);
    let second = IpAddr::from([127, 0, 0, 2]);
    assert!(limiter.allow(first, start));
    assert!(!limiter.allow(second, start));
    assert!(limiter.allow(second, start + SOURCE_IDLE_TTL));
    assert!(!limiter.allow(first, start + SOURCE_IDLE_TTL));
}

#[test]
fn probe_datagram_validation_checks_magic_and_bounds() {
    let mut valid = vec![0u8; PROBE_HEADER_BYTES];
    valid[..PROBE_MAGIC.len()].copy_from_slice(&PROBE_MAGIC);
    assert!(valid_probe(&valid));
    valid.push(0);
    assert!(valid_probe(&valid));

    let mut wrong_magic = valid.clone();
    wrong_magic[0] = b'X';
    assert!(!valid_probe(&wrong_magic));

    let short = vec![0u8; PROBE_HEADER_BYTES - 1];
    assert!(!valid_probe(&short));

    let mut oversized = vec![0u8; MAX_PROBE_DATAGRAM_BYTES + 1];
    oversized[..PROBE_MAGIC.len()].copy_from_slice(&PROBE_MAGIC);
    assert!(!valid_probe(&oversized));
}
