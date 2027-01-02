use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const PROBE_MAGIC: [u8; 4] = *b"STRP";
pub const PROBE_DATAGRAM_BYTES: usize = 16;
pub const PROBE_NONCE_BYTES: usize = 8;
pub const PROBE_SEQUENCE_BYTES: usize = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeDatagram {
    pub nonce: u64,
    pub sequence: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeSummary {
    pub sent: u32,
    pub received: u32,
    pub min_rtt_us: u64,
    pub median_rtt_us: u64,
    pub max_rtt_us: u64,
}

impl ProbeSummary {
    pub fn from_rtts_ns(sent: u32, rtts_ns: &[u64]) -> Self {
        if rtts_ns.is_empty() {
            return Self {
                sent,
                received: 0,
                min_rtt_us: 0,
                median_rtt_us: 0,
                max_rtt_us: 0,
            };
        }
        let mut rtts_us: Vec<u64> = rtts_ns
            .iter()
            .map(|ns| ns.div_ceil(1_000))
            .collect();
        rtts_us.sort_unstable();
        let min_rtt_us = rtts_us[0];
        let max_rtt_us = rtts_us[rtts_us.len() - 1];
        let median_rtt_us = if rtts_us.len() % 2 == 1 {
            rtts_us[rtts_us.len() / 2]
        } else {
            let lower = rtts_us[rtts_us.len() / 2 - 1];
            let upper = rtts_us[rtts_us.len() / 2];
            lower + (upper - lower) / 2
        };
        Self {
            sent,
            received: rtts_us.len() as u32,
            min_rtt_us,
            median_rtt_us,
            max_rtt_us,
        }
    }
}

pub fn encode_probe(nonce: u64, sequence: u32) -> [u8; PROBE_DATAGRAM_BYTES] {
    let mut datagram = [0u8; PROBE_DATAGRAM_BYTES];
    datagram[..4].copy_from_slice(&PROBE_MAGIC);
    datagram[4..12].copy_from_slice(&nonce.to_be_bytes());
    datagram[12..16].copy_from_slice(&sequence.to_be_bytes());
    datagram
}

pub fn decode_probe(datagram: &[u8]) -> Option<ProbeDatagram> {
    if datagram.len() != PROBE_DATAGRAM_BYTES {
        return None;
    }
    if datagram[..4] != PROBE_MAGIC {
        return None;
    }
    let nonce = u64::from_be_bytes(datagram[4..12].try_into().ok()?);
    let sequence = u32::from_be_bytes(datagram[12..16].try_into().ok()?);
    Some(ProbeDatagram { nonce, sequence })
}

pub struct ProbeTracker {
    nonce: u64,
    count: u32,
    timeout: Duration,
    sent: u32,
    pending: BTreeMap<u32, Duration>,
    rtts_ns: Vec<u64>,
}

impl ProbeTracker {
    pub fn new(nonce: u64, count: u32, timeout: Duration) -> Self {
        Self {
            nonce,
            count,
            timeout,
            sent: 0,
            pending: BTreeMap::new(),
            rtts_ns: Vec::new(),
        }
    }

    pub fn start_probe(&mut self, now: Duration) -> Option<(u32, [u8; PROBE_DATAGRAM_BYTES])> {
        if self.sent >= self.count {
            return None;
        }
        let sequence = self.sent;
        self.sent += 1;
        self.pending.insert(sequence, now);
        Some((sequence, encode_probe(self.nonce, sequence)))
    }

    pub fn handle_response(&mut self, datagram: &[u8], now: Duration) -> bool {
        let Some(probe) = decode_probe(datagram) else {
            return false;
        };
        if probe.nonce != self.nonce {
            return false;
        }
        let Some(sent_at) = self.pending.remove(&probe.sequence) else {
            return false;
        };
        let rtt = now.saturating_sub(sent_at);
        let rtt_ns = u64::try_from(rtt.as_nanos()).unwrap_or(u64::MAX);
        self.rtts_ns.push(rtt_ns);
        true
    }

    pub fn expire(&mut self, now: Duration) -> Vec<u32> {
        let mut expired = Vec::new();
        let timeout = self.timeout;
        self.pending.retain(|sequence, sent_at| {
            if now.saturating_sub(*sent_at) >= timeout {
                expired.push(*sequence);
                false
            } else {
                true
            }
        });
        expired
    }

    pub fn sent_count(&self) -> u32 {
        self.sent
    }

    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    pub fn summary(&self) -> ProbeSummary {
        ProbeSummary::from_rtts_ns(self.sent, &self.rtts_ns)
    }

    pub fn is_complete(&self) -> bool {
        self.sent >= self.count && self.pending.is_empty()
    }
}
