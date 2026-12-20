use crate::protocol::P2PReliability;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::time::{Duration, Instant};

pub const MESH_MAGIC: [u8; 2] = *b"LM";
pub const MESH_HEADER_LEN: usize = 28;
pub const MAX_FRAGMENT_PAYLOAD: usize = 1100;
pub const RETRANSMIT_INTERVAL: Duration = Duration::from_millis(150);
pub const MAX_RETRANSMIT_ATTEMPTS: u8 = 20;

pub const KIND_UNRELIABLE: u8 = 1;
pub const KIND_RELIABLE_UNORDERED: u8 = 2;
pub const KIND_RELIABLE_ORDERED: u8 = 3;
pub const KIND_ACK: u8 = 4;
pub const KIND_CONTROL_JSON: u8 = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeshFrame {
    pub kind: u8,
    pub channel: u8,
    pub seq: u32,
    pub frag_idx: u16,
    pub frag_total: u16,
    pub src_peer_id: u64,
    pub dst_peer_id: u64,
    pub payload: Vec<u8>,
}

impl MeshFrame {
    pub fn encode(&self) -> Vec<u8> {
        let mut buf = Vec::with_capacity(MESH_HEADER_LEN + self.payload.len());
        buf.extend_from_slice(&MESH_MAGIC);
        buf.push(self.kind);
        buf.push(self.channel);
        buf.extend_from_slice(&self.seq.to_le_bytes());
        buf.extend_from_slice(&self.frag_idx.to_le_bytes());
        buf.extend_from_slice(&self.frag_total.to_le_bytes());
        buf.extend_from_slice(&self.src_peer_id.to_le_bytes());
        buf.extend_from_slice(&self.dst_peer_id.to_le_bytes());
        buf.extend_from_slice(&self.payload);
        buf
    }

    pub fn decode(raw: &[u8]) -> Option<Self> {
        if raw.len() < MESH_HEADER_LEN || raw[0..2] != MESH_MAGIC {
            return None;
        }
        let kind = raw[2];
        let channel = raw[3];
        let seq = u32::from_le_bytes([raw[4], raw[5], raw[6], raw[7]]);
        let frag_idx = u16::from_le_bytes([raw[8], raw[9]]);
        let frag_total = u16::from_le_bytes([raw[10], raw[11]]);
        let src_peer_id = u64::from_le_bytes(raw[12..20].try_into().ok()?);
        let dst_peer_id = u64::from_le_bytes(raw[20..28].try_into().ok()?);
        Some(Self {
            kind,
            channel,
            seq,
            frag_idx,
            frag_total,
            src_peer_id,
            dst_peer_id,
            payload: raw[MESH_HEADER_LEN..].to_vec(),
        })
    }
}

#[derive(Debug, Clone)]
struct PendingFragment {
    frame: MeshFrame,
    encoded: Vec<u8>,
    last_sent: Instant,
    attempts: u8,
}

#[derive(Debug, Default)]
struct ReassemblyEntry {
    total: u16,
    parts: HashMap<u16, Vec<u8>>,
    created_at: Option<Instant>,
}

const MAX_FRAGS_PER_MESSAGE: u16 = 256;
const MAX_REASSEMBLY_ENTRIES: usize = 64;
const MAX_REASSEMBLY_BYTES: usize = 4 * 1024 * 1024;
const MAX_ORDERED_BUFFERED_PER_CHANNEL: usize = 256;
const MAX_IN_FLIGHT_FRAGMENTS: usize = 2048;
const MAX_SEEN_UNORDERED_PER_CHANNEL: usize = 512;

#[derive(Debug, Default)]
struct OrderedChannelState {
    next_expected_seq: u32,
    buffered: BTreeMap<u32, Vec<u8>>,
}

#[derive(Debug, Default)]
struct UnorderedSeenState {
    order: VecDeque<u32>,
    set: std::collections::HashSet<u32>,
}

impl UnorderedSeenState {
    fn insert_is_new(&mut self, seq: u32) -> bool {
        if !self.set.insert(seq) {
            return false;
        }
        self.order.push_back(seq);
        while self.order.len() > MAX_SEEN_UNORDERED_PER_CHANNEL {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }
}

/// Pure-Rust reliable/unreliable P2P framing, fragmentation, ACK, and ordered delivery engine.
pub struct P2PMultiplexer {
    local_peer_id: u64,
    next_reliable_seq: HashMap<(u64, u8), u32>,
    in_flight: HashMap<(u64, u8, u32, u16), PendingFragment>,
    reassembly: HashMap<(u64, u8, u32), ReassemblyEntry>,
    reassembly_bytes: usize,
    ordered_rx: HashMap<(u64, u8), OrderedChannelState>,
    unordered_seen: HashMap<(u64, u8), UnorderedSeenState>,
    delivered: VecDeque<(u64, u8, Vec<u8>)>,
}

impl P2PMultiplexer {
    pub fn new(local_peer_id: u64) -> Self {
        Self {
            local_peer_id,
            next_reliable_seq: HashMap::new(),
            in_flight: HashMap::new(),
            reassembly: HashMap::new(),
            reassembly_bytes: 0,
            ordered_rx: HashMap::new(),
            unordered_seen: HashMap::new(),
            delivered: VecDeque::new(),
        }
    }

    pub fn local_peer_id(&self) -> u64 {
        self.local_peer_id
    }

    /// Clears all per-peer sequencing, reassembly, and in-flight buffers (used on disconnect/reconnect).
    pub fn reset_peer(&mut self, peer_id: u64) {
        self.next_reliable_seq.retain(|(p, _), _| *p != peer_id);
        self.in_flight.retain(|(p, _, _, _), _| *p != peer_id);
        let mut freed = 0usize;
        self.reassembly.retain(|(p, _, _), entry| {
            if *p == peer_id {
                freed += entry.parts.values().map(Vec::len).sum::<usize>();
                false
            } else {
                true
            }
        });
        self.reassembly_bytes = self.reassembly_bytes.saturating_sub(freed);
        self.ordered_rx.retain(|(p, _), _| *p != peer_id);
        self.unordered_seen.retain(|(p, _), _| *p != peer_id);
    }

    pub fn build_outgoing(
        &mut self,
        dst_peer_id: u64,
        channel: u8,
        reliability: P2PReliability,
        payload: &[u8],
    ) -> Vec<Vec<u8>> {
        let now = Instant::now();
        match reliability {
            P2PReliability::Unreliable => {
                if payload.len() > MAX_FRAGMENT_PAYLOAD {
                    return Vec::new();
                }
                let frame = MeshFrame {
                    kind: KIND_UNRELIABLE,
                    channel,
                    seq: 0,
                    frag_idx: 0,
                    frag_total: 1,
                    src_peer_id: self.local_peer_id,
                    dst_peer_id,
                    payload: payload.to_vec(),
                };
                vec![frame.encode()]
            }
            P2PReliability::ReliableUnordered | P2PReliability::ReliableOrdered => {
                let kind = if reliability == P2PReliability::ReliableOrdered {
                    KIND_RELIABLE_ORDERED
                } else {
                    KIND_RELIABLE_UNORDERED
                };
                let seq_entry = self
                    .next_reliable_seq
                    .entry((dst_peer_id, channel))
                    .or_insert(0);
                let seq = *seq_entry;
                *seq_entry = seq_entry.wrapping_add(1);

                let chunk_count = if payload.is_empty() {
                    1
                } else {
                    payload.len().div_ceil(MAX_FRAGMENT_PAYLOAD)
                };
                let total = chunk_count.min(u16::MAX as usize) as u16;
                let mut wire_packets = Vec::with_capacity(total as usize);

                for idx in 0..total {
                    let start = (idx as usize) * MAX_FRAGMENT_PAYLOAD;
                    let end = (start + MAX_FRAGMENT_PAYLOAD).min(payload.len());
                    let slice = if payload.is_empty() {
                        &[]
                    } else {
                        &payload[start..end]
                    };
                    let frame = MeshFrame {
                        kind,
                        channel,
                        seq,
                        frag_idx: idx,
                        frag_total: total,
                        src_peer_id: self.local_peer_id,
                        dst_peer_id,
                        payload: slice.to_vec(),
                    };
                    let encoded = frame.encode();
                    wire_packets.push(encoded.clone());
                    if self.in_flight.len() < MAX_IN_FLIGHT_FRAGMENTS {
                        self.in_flight.insert(
                            (dst_peer_id, channel, seq, idx),
                            PendingFragment {
                                frame,
                                encoded,
                                last_sent: now,
                                attempts: 1,
                            },
                        );
                    }
                }
                wire_packets
            }
        }
    }

    /// Processes an incoming decoded `MeshFrame`, returning optional ACK wire bytes to send back.
    pub fn on_frame(&mut self, frame: MeshFrame) -> Option<Vec<u8>> {
        match frame.kind {
            KIND_ACK => {
                self.in_flight.remove(&(
                    frame.src_peer_id,
                    frame.channel,
                    frame.seq,
                    frame.frag_idx,
                ));
                None
            }
            KIND_UNRELIABLE => {
                self.delivered
                    .push_back((frame.src_peer_id, frame.channel, frame.payload));
                None
            }
            KIND_RELIABLE_UNORDERED | KIND_RELIABLE_ORDERED => {
                if frame.frag_total == 0
                    || frame.frag_total > MAX_FRAGS_PER_MESSAGE
                    || frame.frag_idx >= frame.frag_total
                    || frame.payload.len() > MAX_FRAGMENT_PAYLOAD
                {
                    return None;
                }
                let ack = MeshFrame {
                    kind: KIND_ACK,
                    channel: frame.channel,
                    seq: frame.seq,
                    frag_idx: frame.frag_idx,
                    frag_total: frame.frag_total,
                    src_peer_id: self.local_peer_id,
                    dst_peer_id: frame.src_peer_id,
                    payload: Vec::new(),
                }
                .encode();

                let complete = if frame.frag_total <= 1 {
                    Some(frame.payload)
                } else {
                    let key = (frame.src_peer_id, frame.channel, frame.seq);
                    if !self.reassembly.contains_key(&key)
                        && self.reassembly.len() >= MAX_REASSEMBLY_ENTRIES
                    {
                        return Some(ack);
                    }
                    let payload_len = frame.payload.len();
                    let is_new_entry = !self.reassembly.contains_key(&key);
                    let entry = self.reassembly.entry(key).or_default();
                    if is_new_entry {
                        entry.total = frame.frag_total;
                        entry.created_at = Some(Instant::now());
                    } else if entry.total != frame.frag_total {
                        return Some(ack);
                    }
                    if let std::collections::hash_map::Entry::Vacant(e) =
                        entry.parts.entry(frame.frag_idx)
                    {
                        if self.reassembly_bytes.saturating_add(payload_len) > MAX_REASSEMBLY_BYTES
                        {
                            return Some(ack);
                        }
                        self.reassembly_bytes += payload_len;
                        e.insert(frame.payload);
                    }
                    if entry.parts.len() == entry.total as usize {
                        let done = self.reassembly.remove(&key)?;
                        let mut merged = Vec::new();
                        for i in 0..done.total {
                            if let Some(chunk) = done.parts.get(&i) {
                                self.reassembly_bytes =
                                    self.reassembly_bytes.saturating_sub(chunk.len());
                                merged.extend_from_slice(chunk);
                            }
                        }
                        Some(merged)
                    } else {
                        None
                    }
                };

                if let Some(full_bytes) = complete {
                    if frame.kind == KIND_RELIABLE_UNORDERED {
                        let seen = self
                            .unordered_seen
                            .entry((frame.src_peer_id, frame.channel))
                            .or_default();
                        if seen.insert_is_new(frame.seq) {
                            self.delivered.push_back((
                                frame.src_peer_id,
                                frame.channel,
                                full_bytes,
                            ));
                        }
                    } else {
                        let st = self
                            .ordered_rx
                            .entry((frame.src_peer_id, frame.channel))
                            .or_default();
                        if frame.seq == st.next_expected_seq {
                            self.delivered.push_back((
                                frame.src_peer_id,
                                frame.channel,
                                full_bytes,
                            ));
                            st.next_expected_seq = st.next_expected_seq.wrapping_add(1);
                            while let Some(next_bytes) = st.buffered.remove(&st.next_expected_seq) {
                                self.delivered.push_back((
                                    frame.src_peer_id,
                                    frame.channel,
                                    next_bytes,
                                ));
                                st.next_expected_seq = st.next_expected_seq.wrapping_add(1);
                            }
                        } else if (frame.seq.wrapping_sub(st.next_expected_seq) as i32) > 0
                            && st.buffered.len() < MAX_ORDERED_BUFFERED_PER_CHANNEL
                        {
                            st.buffered.entry(frame.seq).or_insert(full_bytes);
                        }
                    }
                }
                Some(ack)
            }
            _ => None,
        }
    }

    pub fn poll_delivered(&mut self) -> Vec<(u64, u8, Vec<u8>)> {
        self.delivered.drain(..).collect()
    }

    /// Collects unacknowledged fragments due for retransmission as `(dst_peer_id, wire_bytes)`.
    pub fn poll_retransmits(&mut self) -> Vec<(u64, Vec<u8>)> {
        let now = Instant::now();
        let mut to_send = Vec::new();
        let mut expired = Vec::new();
        for (key, frag) in &mut self.in_flight {
            if now.duration_since(frag.last_sent) >= RETRANSMIT_INTERVAL {
                if frag.attempts >= MAX_RETRANSMIT_ATTEMPTS {
                    expired.push(*key);
                    continue;
                }
                frag.attempts = frag.attempts.saturating_add(1);
                frag.last_sent = now;
                to_send.push((frag.frame.dst_peer_id, frag.encoded.clone()));
            }
        }
        for key in expired {
            self.in_flight.remove(&key);
        }
        // Evict stale incomplete reassemblies after 10 seconds.
        self.reassembly.retain(|_, v| {
            v.created_at
                .is_none_or(|t| t.elapsed() < Duration::from_secs(10))
        });
        to_send
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reliable_ordered_recovers_32k_payload_with_25_percent_packet_drop() {
        let mut sender = P2PMultiplexer::new(1001);
        let mut receiver = P2PMultiplexer::new(2002);

        let payload_a: Vec<u8> = (0..32_768).map(|i| (i % 251) as u8).collect();
        let payload_b: Vec<u8> = (0..4_096).map(|i| ((i * 7) % 253) as u8).collect();

        let mut wire_a =
            sender.build_outgoing(2002, 0, P2PReliability::ReliableOrdered, &payload_a);
        let mut wire_b =
            sender.build_outgoing(2002, 0, P2PReliability::ReliableOrdered, &payload_b);
        assert!(wire_a.len() > 20);

        // Deliver B before A and drop every 4th packet of A (25% loss).
        for (idx, pkt) in wire_b.drain(..).enumerate() {
            if idx % 4 == 1 {
                continue;
            }
            if let Some(ack) = receiver.on_frame(MeshFrame::decode(&pkt).unwrap()) {
                sender.on_frame(MeshFrame::decode(&ack).unwrap());
            }
        }
        for (idx, pkt) in wire_a.drain(..).enumerate() {
            if idx % 4 == 0 {
                continue;
            }
            if let Some(ack) = receiver.on_frame(MeshFrame::decode(&pkt).unwrap()) {
                sender.on_frame(MeshFrame::decode(&ack).unwrap());
            }
        }
        // Must not deliver B before A finishes!
        assert!(receiver.poll_delivered().is_empty());

        // Force retransmit interval elapsed and deliver all retransmitted fragments.
        for frag in sender.in_flight.values_mut() {
            frag.last_sent = Instant::now() - Duration::from_secs(1);
        }
        for (_, pkt) in sender.poll_retransmits() {
            if let Some(ack) = receiver.on_frame(MeshFrame::decode(&pkt).unwrap()) {
                sender.on_frame(MeshFrame::decode(&ack).unwrap());
            }
        }
        let delivered = receiver.poll_delivered();
        assert_eq!(delivered.len(), 2);
        assert_eq!(delivered[0], (1001, 0, payload_a));
        assert_eq!(delivered[1], (1001, 0, payload_b));
        assert!(sender.in_flight.is_empty());
    }
}
