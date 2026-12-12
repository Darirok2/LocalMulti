//! Photon UDP ENet framing: packet headers, commands, CRC32 validation, and fragment reassembly.

use std::collections::{BTreeMap, HashMap};
use std::time::{Duration, Instant};

pub const ENET_HEADER_SIZE: usize = 12;
pub const COMMAND_HEADER_SIZE: usize = 12;
pub const CONNECT_COMMAND_SIZE: usize = 44;
pub const ACK_COMMAND_SIZE: usize = 20;
pub const FRAGMENT_HEADER_SIZE: usize = 32;
pub const UNRELIABLE_HEADER_SIZE: usize = 16;

/// Photon ENet packet flags.
pub const FLAG_PLAIN: u8 = 0x00;
pub const FLAG_CRC: u8 = 0x01;
pub const FLAG_ENCRYPTED: u8 = 0xCC;

/// Standard Photon ENet command types.
pub mod cmd_type {
    pub const ACK: u8 = 1;
    pub const CONNECT: u8 = 2;
    pub const VERIFY_CONNECT: u8 = 3;
    pub const DISCONNECT: u8 = 4;
    pub const PING: u8 = 5;
    pub const SEND_RELIABLE: u8 = 6;
    pub const SEND_UNRELIABLE: u8 = 7;
    pub const SEND_FRAGMENT: u8 = 8;
    pub const SEND_RELIABLE_UNSEQUENCED: u8 = 11;
    pub const SEND_UNSEQUENCED: u8 = 14;
    pub const ACK_UNSEQUENCED: u8 = 16;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnetPacket {
    pub peer_id: u16,
    pub flags: u8,
    pub server_time: u32,
    pub challenge: i32,
    pub commands: Vec<EnetCommand>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnetCommand {
    Ack {
        channel_id: u8,
        reliable_seq: i32,
        ack_reliable_seq: i32,
        ack_sent_time: i32,
    },
    Connect {
        channel_id: u8,
        reliable_seq: i32,
        mtu: i16,
        channel_count: u8,
        raw_tail: [u8; 32],
    },
    VerifyConnect {
        channel_id: u8,
        reliable_seq: i32,
        assigned_peer_id: u16,
        mtu: i16,
        channel_count: u8,
    },
    Disconnect {
        channel_id: u8,
        reliable_seq: i32,
    },
    Ping {
        channel_id: u8,
        reliable_seq: i32,
    },
    SendReliable {
        channel_id: u8,
        cmd_flags: u8,
        reliable_seq: i32,
        payload: Vec<u8>,
        unsequenced: bool,
    },
    SendUnreliable {
        channel_id: u8,
        reliable_seq: i32,
        unreliable_seq: i32,
        payload: Vec<u8>,
    },
    SendFragment {
        channel_id: u8,
        cmd_flags: u8,
        reliable_seq: i32,
        start_seq: i32,
        frag_count: i32,
        frag_num: i32,
        total_len: i32,
        frag_offset: i32,
        payload: Vec<u8>,
    },
}

/// Computes standard ISO-3309 CRC32 matching ExitGames `SupportClass.CalculateCrc`.
pub fn crc32(data: &[u8]) -> u32 {
    const POLY: u32 = 0xEDB8_8320;
    let mut crc = 0xFFFF_FFFF_u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ POLY;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn read_be_u16(buf: &[u8], off: usize) -> Result<u16, String> {
    let slice: [u8; 2] = buf
        .get(off..off + 2)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| format!("truncated u16 at offset {off}"))?;
    Ok(u16::from_be_bytes(slice))
}

fn read_be_i16(buf: &[u8], off: usize) -> Result<i16, String> {
    Ok(read_be_u16(buf, off)? as i16)
}

fn read_be_u32(buf: &[u8], off: usize) -> Result<u32, String> {
    let slice: [u8; 4] = buf
        .get(off..off + 4)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| format!("truncated u32 at offset {off}"))?;
    Ok(u32::from_be_bytes(slice))
}

fn read_be_i32(buf: &[u8], off: usize) -> Result<i32, String> {
    Ok(read_be_u32(buf, off)? as i32)
}

pub fn decode_packet(raw: &[u8]) -> Result<EnetPacket, String> {
    if raw.len() < ENET_HEADER_SIZE {
        return Err(format!("ENet packet too short: {} bytes", raw.len()));
    }

    let peer_id = read_be_u16(raw, 0)?;
    let flags = raw[2];
    let cmd_count = raw[3] as usize;
    let server_time = read_be_u32(raw, 4)?;
    let challenge = read_be_i32(raw, 8)?;

    if flags == FLAG_ENCRYPTED {
        return Err("Encrypted ENet payload is not negotiated in local server mode".to_string());
    }

    let payload_end = if (flags & FLAG_CRC) != 0 {
        if raw.len() < ENET_HEADER_SIZE + 4 {
            return Err("CRC packet missing checksum".to_string());
        }
        let crc_off = raw.len() - 4;
        let expected_crc = read_be_u32(raw, crc_off)?;
        let mut verify_buf = raw[..crc_off].to_vec();
        // Photon calculates CRC over the buffer with CRC bytes temporarily zeroed or stripped; check both conventions.
        let crc_stripped = crc32(&verify_buf);
        verify_buf.extend_from_slice(&[0, 0, 0, 0]);
        let crc_zeroed = crc32(&verify_buf);
        if expected_crc != crc_stripped && expected_crc != crc_zeroed {
            return Err(format!("ENet CRC mismatch: expected {expected_crc:#010x}"));
        }
        crc_off
    } else {
        raw.len()
    };

    let mut commands = Vec::with_capacity(cmd_count.min(32));
    let mut offset = ENET_HEADER_SIZE;
    for _ in 0..cmd_count {
        if offset + COMMAND_HEADER_SIZE > payload_end {
            return Err("truncated ENet command header".to_string());
        }
        let kind = raw[offset];
        let channel_id = raw[offset + 1];
        let cmd_flags = raw[offset + 2];
        let cmd_len = read_be_i32(raw, offset + 4)?;
        let reliable_seq = read_be_i32(raw, offset + 8)?;

        if cmd_len < COMMAND_HEADER_SIZE as i32 {
            return Err(format!("invalid ENet command length {cmd_len}"));
        }
        let cmd_len_usize = cmd_len as usize;
        if offset + cmd_len_usize > payload_end {
            return Err(format!(
                "ENet command exceeds packet boundary: off={offset} len={cmd_len_usize} end={payload_end}"
            ));
        }

        let cmd_slice = &raw[offset..offset + cmd_len_usize];
        let parsed = match kind {
            cmd_type::ACK | cmd_type::ACK_UNSEQUENCED => {
                if cmd_slice.len() < ACK_COMMAND_SIZE {
                    return Err("truncated Ack command".to_string());
                }
                EnetCommand::Ack {
                    channel_id,
                    reliable_seq,
                    ack_reliable_seq: read_be_i32(cmd_slice, 12)?,
                    ack_sent_time: read_be_i32(cmd_slice, 16)?,
                }
            }
            cmd_type::CONNECT => {
                let mtu = if cmd_slice.len() >= 16 {
                    read_be_i16(cmd_slice, 14)?
                } else {
                    1200
                };
                let channel_count = cmd_slice.get(23).copied().unwrap_or(2).max(1);
                let mut raw_tail = [0u8; 32];
                let copy_len = cmd_slice.len().saturating_sub(12).min(32);
                raw_tail[..copy_len].copy_from_slice(&cmd_slice[12..12 + copy_len]);
                EnetCommand::Connect {
                    channel_id,
                    reliable_seq,
                    mtu,
                    channel_count,
                    raw_tail,
                }
            }
            cmd_type::VERIFY_CONNECT => {
                if cmd_slice.len() < 24 {
                    return Err("truncated VerifyConnect command".to_string());
                }
                EnetCommand::VerifyConnect {
                    channel_id,
                    reliable_seq,
                    assigned_peer_id: read_be_u16(cmd_slice, 12)?,
                    mtu: read_be_i16(cmd_slice, 14)?,
                    channel_count: cmd_slice[23],
                }
            }
            cmd_type::DISCONNECT => EnetCommand::Disconnect {
                channel_id,
                reliable_seq,
            },
            cmd_type::PING => EnetCommand::Ping {
                channel_id,
                reliable_seq,
            },
            cmd_type::SEND_RELIABLE | cmd_type::SEND_RELIABLE_UNSEQUENCED => {
                EnetCommand::SendReliable {
                    channel_id,
                    cmd_flags,
                    reliable_seq,
                    payload: cmd_slice[COMMAND_HEADER_SIZE..].to_vec(),
                    unsequenced: kind == cmd_type::SEND_RELIABLE_UNSEQUENCED,
                }
            }
            cmd_type::SEND_UNRELIABLE | cmd_type::SEND_UNSEQUENCED => {
                if cmd_slice.len() < UNRELIABLE_HEADER_SIZE {
                    return Err("truncated SendUnreliable command".to_string());
                }
                EnetCommand::SendUnreliable {
                    channel_id,
                    reliable_seq,
                    unreliable_seq: read_be_i32(cmd_slice, 12)?,
                    payload: cmd_slice[UNRELIABLE_HEADER_SIZE..].to_vec(),
                }
            }
            cmd_type::SEND_FRAGMENT => {
                if cmd_slice.len() < FRAGMENT_HEADER_SIZE {
                    return Err("truncated SendFragment command".to_string());
                }
                EnetCommand::SendFragment {
                    channel_id,
                    cmd_flags,
                    reliable_seq,
                    start_seq: read_be_i32(cmd_slice, 12)?,
                    frag_count: read_be_i32(cmd_slice, 16)?,
                    frag_num: read_be_i32(cmd_slice, 20)?,
                    total_len: read_be_i32(cmd_slice, 24)?,
                    frag_offset: read_be_i32(cmd_slice, 28)?,
                    payload: cmd_slice[FRAGMENT_HEADER_SIZE..].to_vec(),
                }
            }
            other => {
                return Err(format!("unsupported ENet command type {other}"));
            }
        };

        commands.push(parsed);
        offset += cmd_len_usize;
    }

    Ok(EnetPacket {
        peer_id,
        flags,
        server_time,
        challenge,
        commands,
    })
}

fn push_cmd_header(
    out: &mut Vec<u8>,
    kind: u8,
    channel_id: u8,
    cmd_flags: u8,
    cmd_len: usize,
    reliable_seq: i32,
) {
    out.push(kind);
    out.push(channel_id);
    out.push(cmd_flags);
    out.push(0x04);
    out.extend_from_slice(&(cmd_len as i32).to_be_bytes());
    out.extend_from_slice(&reliable_seq.to_be_bytes());
}

pub fn encode_packet(packet: &EnetPacket) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    out.extend_from_slice(&packet.peer_id.to_be_bytes());
    out.push(packet.flags);
    out.push(packet.commands.len() as u8);
    out.extend_from_slice(&packet.server_time.to_be_bytes());
    out.extend_from_slice(&packet.challenge.to_be_bytes());

    for cmd in &packet.commands {
        match cmd {
            EnetCommand::Ack {
                channel_id,
                reliable_seq,
                ack_reliable_seq,
                ack_sent_time,
            } => {
                push_cmd_header(
                    &mut out,
                    cmd_type::ACK,
                    *channel_id,
                    0,
                    ACK_COMMAND_SIZE,
                    *reliable_seq,
                );
                out.extend_from_slice(&ack_reliable_seq.to_be_bytes());
                out.extend_from_slice(&ack_sent_time.to_be_bytes());
            }
            EnetCommand::Connect {
                channel_id,
                reliable_seq,
                raw_tail,
                ..
            } => {
                push_cmd_header(
                    &mut out,
                    cmd_type::CONNECT,
                    *channel_id,
                    1,
                    CONNECT_COMMAND_SIZE,
                    *reliable_seq,
                );
                out.extend_from_slice(raw_tail);
            }
            EnetCommand::VerifyConnect {
                channel_id,
                reliable_seq,
                assigned_peer_id,
                mtu,
                channel_count,
            } => {
                push_cmd_header(
                    &mut out,
                    cmd_type::VERIFY_CONNECT,
                    *channel_id,
                    1,
                    CONNECT_COMMAND_SIZE,
                    *reliable_seq,
                );
                out.extend_from_slice(&assigned_peer_id.to_be_bytes());
                out.extend_from_slice(&(*mtu).to_be_bytes());
                // Window size (4 bytes)
                out.extend_from_slice(&0_i32.to_be_bytes());
                // Channel count + incoming/outgoing bandwidth + throttling defaults (24 bytes)
                out.extend_from_slice(&i32::from(*channel_count).to_be_bytes());
                out.extend_from_slice(&0_i32.to_be_bytes());
                out.extend_from_slice(&0_i32.to_be_bytes());
                out.extend_from_slice(&0_i32.to_be_bytes());
                out.extend_from_slice(&0_i32.to_be_bytes());
                out.extend_from_slice(&0_i32.to_be_bytes());
            }
            EnetCommand::Disconnect {
                channel_id,
                reliable_seq,
            } => {
                push_cmd_header(
                    &mut out,
                    cmd_type::DISCONNECT,
                    *channel_id,
                    0,
                    COMMAND_HEADER_SIZE,
                    *reliable_seq,
                );
            }
            EnetCommand::Ping {
                channel_id,
                reliable_seq,
            } => {
                push_cmd_header(
                    &mut out,
                    cmd_type::PING,
                    *channel_id,
                    1,
                    COMMAND_HEADER_SIZE,
                    *reliable_seq,
                );
            }
            EnetCommand::SendReliable {
                channel_id,
                cmd_flags,
                reliable_seq,
                payload,
                unsequenced,
            } => {
                let kind = if *unsequenced {
                    cmd_type::SEND_RELIABLE_UNSEQUENCED
                } else {
                    cmd_type::SEND_RELIABLE
                };
                push_cmd_header(
                    &mut out,
                    kind,
                    *channel_id,
                    *cmd_flags,
                    COMMAND_HEADER_SIZE + payload.len(),
                    *reliable_seq,
                );
                out.extend_from_slice(payload);
            }
            EnetCommand::SendUnreliable {
                channel_id,
                reliable_seq,
                unreliable_seq,
                payload,
            } => {
                push_cmd_header(
                    &mut out,
                    cmd_type::SEND_UNRELIABLE,
                    *channel_id,
                    0,
                    UNRELIABLE_HEADER_SIZE + payload.len(),
                    *reliable_seq,
                );
                out.extend_from_slice(&unreliable_seq.to_be_bytes());
                out.extend_from_slice(payload);
            }
            EnetCommand::SendFragment {
                channel_id,
                cmd_flags,
                reliable_seq,
                start_seq,
                frag_count,
                frag_num,
                total_len,
                frag_offset,
                payload,
            } => {
                push_cmd_header(
                    &mut out,
                    cmd_type::SEND_FRAGMENT,
                    *channel_id,
                    *cmd_flags,
                    FRAGMENT_HEADER_SIZE + payload.len(),
                    *reliable_seq,
                );
                out.extend_from_slice(&start_seq.to_be_bytes());
                out.extend_from_slice(&frag_count.to_be_bytes());
                out.extend_from_slice(&frag_num.to_be_bytes());
                out.extend_from_slice(&total_len.to_be_bytes());
                out.extend_from_slice(&frag_offset.to_be_bytes());
                out.extend_from_slice(payload);
            }
        }
    }

    if (packet.flags & FLAG_CRC) != 0 {
        let pos = out.len();
        out.extend_from_slice(&[0, 0, 0, 0]);
        let sum = crc32(&out);
        out[pos..pos + 4].copy_from_slice(&sum.to_be_bytes());
    }

    out
}

const MAX_PENDING_FRAGMENTS: usize = 16;
const MAX_PENDING_FRAGMENT_BYTES: usize = 2 * 1024 * 1024;
const MAX_FRAGMENT_COUNT: usize = 2048;
const FRAGMENT_TTL: Duration = Duration::from_secs(10);

#[derive(Debug)]
struct PendingFragment {
    frag_count: usize,
    total_len: usize,
    buffered_bytes: usize,
    created_at: Instant,
    chunks: BTreeMap<usize, Vec<u8>>,
}

/// Incoming fragment descriptor passed into [`FragmentAssembler::push_fragment`].
pub struct FragmentPiece<'a> {
    pub channel_id: u8,
    pub start_seq: i32,
    pub frag_count: i32,
    pub frag_num: i32,
    pub total_len: i32,
    pub frag_offset: i32,
    pub payload: &'a [u8],
}

/// Reassembles Photon `SendFragment` chunks per `(channel_id, start_seq)`.
#[derive(Debug, Default)]
pub struct FragmentAssembler {
    pending: HashMap<(u8, i32), PendingFragment>,
    total_buffered_bytes: usize,
}

impl FragmentAssembler {
    fn evict_expired(&mut self, now: Instant) {
        let mut removed_bytes = 0usize;
        self.pending.retain(|_, entry| {
            let keep = now.duration_since(entry.created_at) <= FRAGMENT_TTL;
            if !keep {
                removed_bytes = removed_bytes.saturating_add(entry.buffered_bytes);
            }
            keep
        });
        self.total_buffered_bytes = self.total_buffered_bytes.saturating_sub(removed_bytes);
    }

    pub fn push_fragment(&mut self, piece: FragmentPiece<'_>) -> Result<Option<Vec<u8>>, String> {
        if piece.frag_count <= 0
            || piece.frag_num < 0
            || piece.frag_num >= piece.frag_count
            || piece.total_len < 0
            || piece.frag_offset < 0
        {
            return Err("invalid Photon fragment header".to_string());
        }
        let frag_count_u = piece.frag_count as usize;
        let frag_num_u = piece.frag_num as usize;
        let total_len_u = piece.total_len as usize;
        let frag_offset_u = piece.frag_offset as usize;
        if frag_count_u > MAX_FRAGMENT_COUNT {
            return Err("Photon fragment count exceeds limit".to_string());
        }
        if total_len_u > MAX_PENDING_FRAGMENT_BYTES
            || frag_offset_u.saturating_add(piece.payload.len()) > total_len_u
        {
            return Err("Photon fragment bounds exceed total length".to_string());
        }

        let now = Instant::now();
        self.evict_expired(now);

        let key = (piece.channel_id, piece.start_seq);
        if !self.pending.contains_key(&key) {
            if self.pending.len() >= MAX_PENDING_FRAGMENTS {
                return Err("Photon pending fragment table full".to_string());
            }
            self.pending.insert(
                key,
                PendingFragment {
                    frag_count: frag_count_u,
                    total_len: total_len_u,
                    buffered_bytes: 0,
                    created_at: now,
                    chunks: BTreeMap::new(),
                },
            );
        }

        let (entry_count, entry_total_len) = {
            let entry = self
                .pending
                .get(&key)
                .ok_or_else(|| "missing pending fragment entry".to_string())?;
            (entry.frag_count, entry.total_len)
        };
        if entry_count != frag_count_u || entry_total_len != total_len_u {
            return Err("Photon fragment metadata mismatch".to_string());
        }

        let already_exists = self
            .pending
            .get(&key)
            .is_some_and(|e| e.chunks.contains_key(&frag_num_u));
        if already_exists {
            return Ok(None);
        }

        if self
            .total_buffered_bytes
            .saturating_add(piece.payload.len())
            > MAX_PENDING_FRAGMENT_BYTES
        {
            return Err("Photon fragment memory cap exceeded".to_string());
        }

        let is_complete = {
            let entry = self
                .pending
                .get_mut(&key)
                .ok_or_else(|| "missing pending fragment entry".to_string())?;
            entry.buffered_bytes = entry.buffered_bytes.saturating_add(piece.payload.len());
            self.total_buffered_bytes = self
                .total_buffered_bytes
                .saturating_add(piece.payload.len());
            entry.chunks.insert(frag_num_u, piece.payload.to_vec());
            entry.chunks.len() >= entry.frag_count
        };

        if !is_complete {
            return Ok(None);
        }

        let completed = self
            .pending
            .remove(&key)
            .ok_or_else(|| "missing entry".to_string())?;
        self.total_buffered_bytes = self
            .total_buffered_bytes
            .saturating_sub(completed.buffered_bytes);

        let actual_total: usize = completed.chunks.values().map(Vec::len).sum();
        if actual_total != completed.total_len {
            return Err("Photon assembled fragment size mismatch".to_string());
        }

        let mut assembled = Vec::with_capacity(actual_total);
        for idx in 0..completed.frag_count {
            let chunk = completed
                .chunks
                .get(&idx)
                .ok_or_else(|| format!("missing fragment index {idx}"))?;
            assembled.extend_from_slice(chunk);
        }
        Ok(Some(assembled))
    }
}

/// Splits a reliable payload into `SendReliable` (if small) or `SendFragment` commands under `max_chunk`.
pub fn chunk_reliable_payload(
    channel_id: u8,
    mut next_seq: i32,
    payload: Vec<u8>,
    max_chunk: usize,
) -> (Vec<EnetCommand>, i32) {
    let chunk_limit = max_chunk.max(256);
    if payload.len() <= chunk_limit {
        let cmd = EnetCommand::SendReliable {
            channel_id,
            cmd_flags: 1,
            reliable_seq: next_seq,
            payload,
            unsequenced: false,
        };
        next_seq = next_seq.wrapping_add(1);
        return (vec![cmd], next_seq);
    }

    let total_len = payload.len() as i32;
    let frag_count = payload.len().div_ceil(chunk_limit) as i32;
    let start_seq = next_seq;
    let mut cmds = Vec::with_capacity(frag_count as usize);
    let mut offset = 0usize;
    let mut frag_num = 0i32;

    while offset < payload.len() {
        let end = (offset + chunk_limit).min(payload.len());
        cmds.push(EnetCommand::SendFragment {
            channel_id,
            cmd_flags: 1,
            reliable_seq: next_seq,
            start_seq,
            frag_count,
            frag_num,
            total_len,
            frag_offset: offset as i32,
            payload: payload[offset..end].to_vec(),
        });
        next_seq = next_seq.wrapping_add(1);
        frag_num += 1;
        offset = end;
    }

    (cmds, next_seq)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_packet_and_crc() {
        let pkt = EnetPacket {
            peer_id: 42,
            flags: FLAG_CRC,
            server_time: 123456,
            challenge: 0x11223344,
            commands: vec![
                EnetCommand::Ack {
                    channel_id: 0,
                    reliable_seq: 1,
                    ack_reliable_seq: 7,
                    ack_sent_time: 500,
                },
                EnetCommand::SendReliable {
                    channel_id: 0,
                    cmd_flags: 1,
                    reliable_seq: 2,
                    payload: vec![0xF3, 0x01],
                    unsequenced: false,
                },
            ],
        };
        let bytes = encode_packet(&pkt);
        let decoded = decode_packet(&bytes).expect("decode CRC packet");
        assert_eq!(decoded, pkt);
    }

    #[test]
    fn reassemble_fragmented_payload() {
        let data: Vec<u8> = (0..1500).map(|i| (i % 251) as u8).collect();
        let (cmds, next_seq) = chunk_reliable_payload(0, 10, data.clone(), 400);
        assert_eq!(cmds.len(), 4);
        assert_eq!(next_seq, 14);

        let mut assembler = FragmentAssembler::default();
        let mut result = None;
        for cmd in cmds {
            if let EnetCommand::SendFragment {
                channel_id,
                start_seq,
                frag_count,
                frag_num,
                total_len,
                frag_offset,
                payload,
                ..
            } = cmd
            {
                result = assembler
                    .push_fragment(FragmentPiece {
                        channel_id,
                        start_seq,
                        frag_count,
                        frag_num,
                        total_len,
                        frag_offset,
                        payload: &payload,
                    })
                    .expect("push fragment");
            }
        }
        assert_eq!(result.expect("reassembled"), data);
    }

    #[test]
    fn rejects_fragment_metadata_mismatch_and_cap_exceeded() {
        let mut assembler = FragmentAssembler::default();
        let piece1 = FragmentPiece {
            channel_id: 0,
            start_seq: 100,
            frag_count: 2,
            frag_num: 0,
            total_len: 1000,
            frag_offset: 0,
            payload: &[1u8; 500],
        };
        assert_eq!(assembler.push_fragment(piece1).unwrap(), None);

        // Metadata mismatch on second fragment must error cleanly
        let bad_piece = FragmentPiece {
            channel_id: 0,
            start_seq: 100,
            frag_count: 3,
            frag_num: 1,
            total_len: 1000,
            frag_offset: 500,
            payload: &[2u8; 500],
        };
        assert!(assembler.push_fragment(bad_piece).is_err());

        // Pending groups cap (> 16 groups; piece1 above already holds 1 pending group)
        for i in 1..=15 {
            let p = FragmentPiece {
                channel_id: 0,
                start_seq: 200 + i,
                frag_count: 2,
                frag_num: 0,
                total_len: 200,
                frag_offset: 0,
                payload: &[0u8; 100],
            };
            assert!(assembler.push_fragment(p).is_ok());
        }
        let overflow = FragmentPiece {
            channel_id: 0,
            start_seq: 999,
            frag_count: 2,
            frag_num: 0,
            total_len: 200,
            frag_offset: 0,
            payload: &[0u8; 100],
        };
        assert!(assembler.push_fragment(overflow).is_err());
    }
}
