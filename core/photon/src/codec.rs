//! Dual GpBinaryV16 and GpBinaryV18 Photon wire serializer / deserializer.

use std::collections::BTreeMap;

use crate::protocol::{
    EventData, MessageType, OperationRequest, OperationResponse, ParamMap, PhotonMessage,
    PhotonValue, WireProtocol,
};

const MAGIC: u8 = 0xF3;
const RAW_PING_MAGIC: u8 = 0xF0;
const MAX_DECODE_DEPTH: u8 = 32;
const MAX_DECODE_ELEMENTS: usize = 8192;
const MAX_CONTAINER_LEN: usize = 4096;

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
    depth: u8,
    elements_left: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            depth: 0,
            elements_left: MAX_DECODE_ELEMENTS,
        }
    }

    fn enter_depth(&mut self) -> Result<(), String> {
        if self.depth >= MAX_DECODE_DEPTH {
            return Err("max nesting depth exceeded".to_string());
        }
        self.depth += 1;
        Ok(())
    }

    fn leave_depth(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    fn reserve_elements(&mut self, count: usize, min_bytes_per_item: usize) -> Result<(), String> {
        if count > MAX_CONTAINER_LEN || count > self.elements_left {
            return Err(format!("container element count {count} exceeds limit"));
        }
        let remaining_bytes = self.buf.len().saturating_sub(self.pos);
        if min_bytes_per_item > 0 && count.saturating_mul(min_bytes_per_item) > remaining_bytes {
            return Err(format!(
                "container length {count} exceeds remaining packet bytes ({remaining_bytes})"
            ));
        }
        self.elements_left -= count;
        Ok(())
    }

    fn read_u8(&mut self) -> Result<u8, String> {
        let b = *self
            .buf
            .get(self.pos)
            .ok_or_else(|| format!("EOF reading u8 at {}", self.pos))?;
        self.pos += 1;
        Ok(b)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "byte length overflow".to_string())?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| format!("EOF reading {len} bytes at {}", self.pos))?;
        self.pos = end;
        Ok(slice)
    }

    fn read_be_u16(&mut self) -> Result<u16, String> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn read_be_i16(&mut self) -> Result<i16, String> {
        Ok(self.read_be_u16()? as i16)
    }

    fn read_be_i32(&mut self) -> Result<i32, String> {
        let b = self.read_bytes(4)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_be_i64(&mut self) -> Result<i64, String> {
        let b = self.read_bytes(8)?;
        Ok(i64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_be_f32(&mut self) -> Result<f32, String> {
        let b = self.read_bytes(4)?;
        Ok(f32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_be_f64(&mut self) -> Result<f64, String> {
        let b = self.read_bytes(8)?;
        Ok(f64::from_be_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_le_i16(&mut self) -> Result<i16, String> {
        let b = self.read_bytes(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    fn read_le_u16(&mut self) -> Result<u16, String> {
        let b = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_le_f32(&mut self) -> Result<f32, String> {
        let b = self.read_bytes(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_le_f64(&mut self) -> Result<f64, String> {
        let b = self.read_bytes(8)?;
        Ok(f64::from_le_bytes([
            b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
        ]))
    }

    fn read_uvarint(&mut self) -> Result<u64, String> {
        let mut value = 0u64;
        let mut shift = 0u32;
        for _ in 0..10 {
            let b = self.read_u8()?;
            value |= u64::from(b & 0x7F) << shift;
            if (b & 0x80) == 0 {
                return Ok(value);
            }
            shift += 7;
        }
        Err("V18 varint exceeds 10 bytes".to_string())
    }

    fn read_zigzag_i32(&mut self) -> Result<i32, String> {
        let n = self.read_uvarint()? as u32;
        Ok(((n >> 1) as i32) ^ -((n & 1) as i32))
    }

    fn read_zigzag_i64(&mut self) -> Result<i64, String> {
        let n = self.read_uvarint()?;
        Ok(((n >> 1) as i64) ^ -((n & 1) as i64))
    }
}

fn write_uvarint(out: &mut Vec<u8>, mut val: u64) {
    loop {
        let byte = (val & 0x7F) as u8;
        val >>= 7;
        if val == 0 {
            out.push(byte);
            break;
        }
        out.push(byte | 0x80);
    }
}

fn write_zigzag_i32(out: &mut Vec<u8>, val: i32) {
    let encoded = ((val << 1) ^ (val >> 31)) as u32;
    write_uvarint(out, u64::from(encoded));
}

fn write_zigzag_i64(out: &mut Vec<u8>, val: i64) {
    let encoded = ((val << 1) ^ (val >> 63)) as u64;
    write_uvarint(out, encoded);
}

// ============================================================================
// GpBinaryV16
// ============================================================================

mod v16 {
    pub const NULL: u8 = 0x2A; // '*'
    pub const ZERO: u8 = 0x00;
    pub const DICTIONARY: u8 = 0x44; // 'D'
    pub const STRING_ARRAY: u8 = 0x61; // 'a'
    pub const BYTE: u8 = 0x62; // 'b'
    pub const CUSTOM: u8 = 0x63; // 'c'
    pub const DOUBLE: u8 = 0x64; // 'd'
    pub const EVENT_DATA: u8 = 0x65; // 'e'
    pub const FLOAT: u8 = 0x66; // 'f'
    pub const HASHTABLE: u8 = 0x68; // 'h'
    pub const INTEGER: u8 = 0x69; // 'i'
    pub const SHORT: u8 = 0x6B; // 'k'
    pub const LONG: u8 = 0x6C; // 'l'
    pub const INT_ARRAY: u8 = 0x6E; // 'n'
    pub const BOOLEAN: u8 = 0x6F; // 'o'
    pub const OPERATION_RESPONSE: u8 = 0x70; // 'p'
    pub const OPERATION_REQUEST: u8 = 0x71; // 'q'
    pub const STRING: u8 = 0x73; // 's'
    pub const BYTE_ARRAY: u8 = 0x78; // 'x'
    pub const ARRAY: u8 = 0x79; // 'y'
    pub const OBJECT_ARRAY: u8 = 0x7A; // 'z'
}

fn read_v16_param_map(c: &mut Cursor<'_>) -> Result<ParamMap, String> {
    let count = c.read_be_u16()? as usize;
    c.reserve_elements(count, 2)?;
    let mut map = BTreeMap::new();
    for _ in 0..count {
        let key = c.read_u8()?;
        let val = read_v16_typed(c)?;
        map.insert(key, val);
    }
    Ok(map)
}

fn read_v16_op_req(c: &mut Cursor<'_>) -> Result<OperationRequest, String> {
    c.enter_depth()?;
    let res = (|| {
        let op_code = c.read_u8()?;
        let params = read_v16_param_map(c)?;
        Ok(OperationRequest { op_code, params })
    })();
    c.leave_depth();
    res
}

fn read_v16_op_resp(c: &mut Cursor<'_>) -> Result<OperationResponse, String> {
    c.enter_depth()?;
    let res = (|| {
        let op_code = c.read_u8()?;
        let return_code = c.read_be_i16()?;
        let debug_message = match read_v16_typed(c)? {
            PhotonValue::String(s) => Some(s),
            _ => None,
        };
        let params = read_v16_param_map(c)?;
        Ok(OperationResponse {
            op_code,
            return_code,
            debug_message,
            params,
        })
    })();
    c.leave_depth();
    res
}

fn read_v16_event(c: &mut Cursor<'_>) -> Result<EventData, String> {
    c.enter_depth()?;
    let res = (|| {
        let code = c.read_u8()?;
        let params = read_v16_param_map(c)?;
        Ok(EventData { code, params })
    })();
    c.leave_depth();
    res
}

fn read_v16_typed(c: &mut Cursor<'_>) -> Result<PhotonValue, String> {
    let tag = c.read_u8()?;
    read_v16_value(c, tag)
}

fn v16_tag_consumes_zero_bytes(tag: u8) -> bool {
    matches!(tag, v16::NULL | v16::ZERO)
}

fn read_v16_value(c: &mut Cursor<'_>, tag: u8) -> Result<PhotonValue, String> {
    c.enter_depth()?;
    let res = read_v16_value_inner(c, tag);
    c.leave_depth();
    res
}

fn read_v16_value_inner(c: &mut Cursor<'_>, tag: u8) -> Result<PhotonValue, String> {
    match tag {
        v16::NULL | v16::ZERO => Ok(PhotonValue::Null),
        v16::BOOLEAN => Ok(PhotonValue::Bool(c.read_u8()? != 0)),
        v16::BYTE => Ok(PhotonValue::Byte(c.read_u8()?)),
        v16::SHORT => Ok(PhotonValue::Short(c.read_be_i16()?)),
        v16::INTEGER => Ok(PhotonValue::Int(c.read_be_i32()?)),
        v16::LONG => Ok(PhotonValue::Long(c.read_be_i64()?)),
        v16::FLOAT => Ok(PhotonValue::Float(c.read_be_f32()?)),
        v16::DOUBLE => Ok(PhotonValue::Double(c.read_be_f64()?)),
        v16::STRING => {
            let len = c.read_be_u16()? as usize;
            let bytes = c.read_bytes(len)?;
            Ok(PhotonValue::String(
                String::from_utf8_lossy(bytes).into_owned(),
            ))
        }
        v16::BYTE_ARRAY => {
            let len = c.read_be_i32()?.max(0) as usize;
            Ok(PhotonValue::ByteArray(c.read_bytes(len)?.to_vec()))
        }
        v16::INT_ARRAY => {
            let len = c.read_be_i32()?.max(0) as usize;
            c.reserve_elements(len, 4)?;
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                items.push(c.read_be_i32()?);
            }
            Ok(PhotonValue::IntArray(items))
        }
        v16::STRING_ARRAY => {
            let len = c.read_be_u16()? as usize;
            c.reserve_elements(len, 2)?;
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                let slen = c.read_be_u16()? as usize;
                let sbytes = c.read_bytes(slen)?;
                items.push(String::from_utf8_lossy(sbytes).into_owned());
            }
            Ok(PhotonValue::StringArray(items))
        }
        v16::OBJECT_ARRAY => {
            let len = c.read_be_u16()? as usize;
            c.reserve_elements(len, 1)?;
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                items.push(read_v16_typed(c)?);
            }
            Ok(PhotonValue::ObjectArray(items))
        }
        v16::ARRAY => {
            let len = c.read_be_u16()? as usize;
            let elem_tag = c.read_u8()?;
            let min_b = usize::from(!v16_tag_consumes_zero_bytes(elem_tag));
            c.reserve_elements(len, min_b)?;
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                items.push(read_v16_value(c, elem_tag)?);
            }
            Ok(PhotonValue::Array(elem_tag, items))
        }
        v16::HASHTABLE => {
            let count = c.read_be_u16()? as usize;
            c.reserve_elements(count, 2)?;
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                let k = read_v16_typed(c)?;
                let v = read_v16_typed(c)?;
                entries.push((k, v));
            }
            Ok(PhotonValue::Hashtable(entries))
        }
        v16::DICTIONARY => {
            let key_tag = c.read_u8()?;
            let val_tag = c.read_u8()?;
            let count = c.read_be_u16()? as usize;
            let key_min = if key_tag == 0 || key_tag == v16::NULL {
                1
            } else {
                usize::from(!v16_tag_consumes_zero_bytes(key_tag))
            };
            let val_min = if val_tag == 0 || val_tag == v16::NULL {
                1
            } else {
                usize::from(!v16_tag_consumes_zero_bytes(val_tag))
            };
            c.reserve_elements(count, key_min + val_min)?;
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                let k = if key_tag == 0 || key_tag == v16::NULL {
                    read_v16_typed(c)?
                } else {
                    read_v16_value(c, key_tag)?
                };
                let v = if val_tag == 0 || val_tag == v16::NULL {
                    read_v16_typed(c)?
                } else {
                    read_v16_value(c, val_tag)?
                };
                entries.push((k, v));
            }
            Ok(PhotonValue::Dictionary(key_tag, val_tag, entries))
        }
        v16::CUSTOM => {
            let code = c.read_u8()?;
            let len = c.read_be_u16()? as usize;
            let bytes = c.read_bytes(len)?.to_vec();
            Ok(PhotonValue::Custom(code, bytes))
        }
        v16::OPERATION_REQUEST => Ok(PhotonValue::OperationRequest(read_v16_op_req(c)?)),
        v16::OPERATION_RESPONSE => Ok(PhotonValue::OperationResponse(read_v16_op_resp(c)?)),
        v16::EVENT_DATA => Ok(PhotonValue::EventData(read_v16_event(c)?)),
        other => Err(format!("unsupported V16 type tag {other:#04x}")),
    }
}

fn v16_tag_for(val: &PhotonValue) -> u8 {
    match val {
        PhotonValue::Null => v16::NULL,
        PhotonValue::Bool(_) => v16::BOOLEAN,
        PhotonValue::Byte(_) => v16::BYTE,
        PhotonValue::Short(_) => v16::SHORT,
        PhotonValue::Int(_) => v16::INTEGER,
        PhotonValue::Long(_) => v16::LONG,
        PhotonValue::Float(_) => v16::FLOAT,
        PhotonValue::Double(_) => v16::DOUBLE,
        PhotonValue::String(_) => v16::STRING,
        PhotonValue::ByteArray(_) => v16::BYTE_ARRAY,
        PhotonValue::IntArray(_) => v16::INT_ARRAY,
        PhotonValue::StringArray(_) => v16::STRING_ARRAY,
        PhotonValue::ObjectArray(_) => v16::OBJECT_ARRAY,
        PhotonValue::Array(_, _) => v16::ARRAY,
        PhotonValue::Hashtable(_) => v16::HASHTABLE,
        PhotonValue::Dictionary(_, _, _) => v16::DICTIONARY,
        PhotonValue::Custom(_, _) => v16::CUSTOM,
        PhotonValue::OperationRequest(_) => v16::OPERATION_REQUEST,
        PhotonValue::OperationResponse(_) => v16::OPERATION_RESPONSE,
        PhotonValue::EventData(_) => v16::EVENT_DATA,
        PhotonValue::LongArray(_)
        | PhotonValue::ShortArray(_)
        | PhotonValue::FloatArray(_)
        | PhotonValue::DoubleArray(_)
        | PhotonValue::BoolArray(_) => v16::ARRAY,
    }
}

fn write_v16_typed(out: &mut Vec<u8>, val: &PhotonValue) {
    out.push(v16_tag_for(val));
    write_v16_untagged(out, val);
}

fn write_v16_untagged(out: &mut Vec<u8>, val: &PhotonValue) {
    match val {
        PhotonValue::Null => {}
        PhotonValue::Bool(v) => out.push(u8::from(*v)),
        PhotonValue::Byte(v) => out.push(*v),
        PhotonValue::Short(v) => out.extend_from_slice(&v.to_be_bytes()),
        PhotonValue::Int(v) => out.extend_from_slice(&v.to_be_bytes()),
        PhotonValue::Long(v) => out.extend_from_slice(&v.to_be_bytes()),
        PhotonValue::Float(v) => out.extend_from_slice(&v.to_be_bytes()),
        PhotonValue::Double(v) => out.extend_from_slice(&v.to_be_bytes()),
        PhotonValue::String(s) => {
            let bytes = s.as_bytes();
            let len = bytes.len().min(u16::MAX as usize) as u16;
            out.extend_from_slice(&len.to_be_bytes());
            out.extend_from_slice(&bytes[..len as usize]);
        }
        PhotonValue::ByteArray(bytes) => {
            out.extend_from_slice(&(bytes.len() as i32).to_be_bytes());
            out.extend_from_slice(bytes);
        }
        PhotonValue::IntArray(items) => {
            out.extend_from_slice(&(items.len() as i32).to_be_bytes());
            for item in items {
                out.extend_from_slice(&item.to_be_bytes());
            }
        }
        PhotonValue::StringArray(items) => {
            out.extend_from_slice(&(items.len() as u16).to_be_bytes());
            for item in items {
                let bytes = item.as_bytes();
                let len = bytes.len().min(u16::MAX as usize) as u16;
                out.extend_from_slice(&len.to_be_bytes());
                out.extend_from_slice(&bytes[..len as usize]);
            }
        }
        PhotonValue::ObjectArray(items) => {
            out.extend_from_slice(&(items.len() as u16).to_be_bytes());
            for item in items {
                write_v16_typed(out, item);
            }
        }
        PhotonValue::Array(elem_tag, items) => {
            out.extend_from_slice(&(items.len() as u16).to_be_bytes());
            out.push(*elem_tag);
            for item in items {
                write_v16_untagged(out, item);
            }
        }
        PhotonValue::LongArray(items) => {
            out.extend_from_slice(&(items.len() as u16).to_be_bytes());
            out.push(v16::LONG);
            for item in items {
                out.extend_from_slice(&item.to_be_bytes());
            }
        }
        PhotonValue::ShortArray(items) => {
            out.extend_from_slice(&(items.len() as u16).to_be_bytes());
            out.push(v16::SHORT);
            for item in items {
                out.extend_from_slice(&item.to_be_bytes());
            }
        }
        PhotonValue::FloatArray(items) => {
            out.extend_from_slice(&(items.len() as u16).to_be_bytes());
            out.push(v16::FLOAT);
            for item in items {
                out.extend_from_slice(&item.to_be_bytes());
            }
        }
        PhotonValue::DoubleArray(items) => {
            out.extend_from_slice(&(items.len() as u16).to_be_bytes());
            out.push(v16::DOUBLE);
            for item in items {
                out.extend_from_slice(&item.to_be_bytes());
            }
        }
        PhotonValue::BoolArray(items) => {
            out.extend_from_slice(&(items.len() as u16).to_be_bytes());
            out.push(v16::BOOLEAN);
            for item in items {
                out.push(u8::from(*item));
            }
        }
        PhotonValue::Hashtable(entries) => {
            out.extend_from_slice(&(entries.len() as u16).to_be_bytes());
            for (k, v) in entries {
                write_v16_typed(out, k);
                write_v16_typed(out, v);
            }
        }
        PhotonValue::Dictionary(k_tag, v_tag, entries) => {
            out.push(*k_tag);
            out.push(*v_tag);
            out.extend_from_slice(&(entries.len() as u16).to_be_bytes());
            for (k, v) in entries {
                if *k_tag == 0 || *k_tag == v16::NULL {
                    write_v16_typed(out, k);
                } else {
                    write_v16_untagged(out, k);
                }
                if *v_tag == 0 || *v_tag == v16::NULL {
                    write_v16_typed(out, v);
                } else {
                    write_v16_untagged(out, v);
                }
            }
        }
        PhotonValue::Custom(code, bytes) => {
            out.push(*code);
            out.extend_from_slice(&(bytes.len() as u16).to_be_bytes());
            out.extend_from_slice(bytes);
        }
        PhotonValue::OperationRequest(req) => write_v16_op_req(out, req),
        PhotonValue::OperationResponse(resp) => write_v16_op_resp(out, resp),
        PhotonValue::EventData(ev) => write_v16_event(out, ev),
    }
}

fn write_v16_params(out: &mut Vec<u8>, params: &ParamMap) {
    out.extend_from_slice(&(params.len() as u16).to_be_bytes());
    for (&k, v) in params {
        out.push(k);
        write_v16_typed(out, v);
    }
}

fn write_v16_op_req(out: &mut Vec<u8>, req: &OperationRequest) {
    out.push(req.op_code);
    write_v16_params(out, &req.params);
}

fn write_v16_op_resp(out: &mut Vec<u8>, resp: &OperationResponse) {
    out.push(resp.op_code);
    out.extend_from_slice(&resp.return_code.to_be_bytes());
    match &resp.debug_message {
        Some(msg) => {
            out.push(v16::STRING);
            write_v16_untagged(out, &PhotonValue::String(msg.clone()));
        }
        None => out.push(v16::NULL),
    }
    write_v16_params(out, &resp.params);
}

fn write_v16_event(out: &mut Vec<u8>, ev: &EventData) {
    out.push(ev.code);
    write_v16_params(out, &ev.params);
}

// ============================================================================
// GpBinaryV18
// ============================================================================

mod v18 {
    pub const UNKNOWN: u8 = 0;
    pub const BOOLEAN: u8 = 2;
    pub const BYTE: u8 = 3;
    pub const SHORT: u8 = 4;
    pub const FLOAT: u8 = 5;
    pub const DOUBLE: u8 = 6;
    pub const STRING: u8 = 7;
    pub const COMPRESSED_INT: u8 = 9;
    pub const COMPRESSED_LONG: u8 = 10;
    pub const INT1: u8 = 11;
    pub const INT1_NEG: u8 = 12;
    pub const INT2: u8 = 13;
    pub const INT2_NEG: u8 = 14;
    pub const L1: u8 = 15;
    pub const L1_NEG: u8 = 16;
    pub const L2: u8 = 17;
    pub const L2_NEG: u8 = 18;
    pub const CUSTOM: u8 = 19;
    pub const DICTIONARY: u8 = 20;
    pub const HASHTABLE: u8 = 21;
    pub const OBJECT_ARRAY: u8 = 23;
    pub const OPERATION_REQUEST: u8 = 24;
    pub const OPERATION_RESPONSE: u8 = 25;
    pub const EVENT_DATA: u8 = 26;
    pub const BOOLEAN_FALSE: u8 = 27;
    pub const BOOLEAN_TRUE: u8 = 28;
    pub const SHORT_ZERO: u8 = 29;
    pub const INT_ZERO: u8 = 30;
    pub const LONG_ZERO: u8 = 31;
    pub const FLOAT_ZERO: u8 = 32;
    pub const DOUBLE_ZERO: u8 = 33;
    pub const BYTE_ZERO: u8 = 34;
    pub const ARRAY_BIT: u8 = 0x40;
    pub const CUSTOM_SLIM_BASE: u8 = 0x80;
}

fn read_v18_param_map(c: &mut Cursor<'_>) -> Result<ParamMap, String> {
    let count = c.read_u8()? as usize;
    c.reserve_elements(count, 2)?;
    let mut map = BTreeMap::new();
    for _ in 0..count {
        let key = c.read_u8()?;
        let val = read_v18_typed(c)?;
        map.insert(key, val);
    }
    Ok(map)
}

fn read_v18_op_req(c: &mut Cursor<'_>) -> Result<OperationRequest, String> {
    c.enter_depth()?;
    let res = (|| {
        let op_code = c.read_u8()?;
        let params = read_v18_param_map(c)?;
        Ok(OperationRequest { op_code, params })
    })();
    c.leave_depth();
    res
}

fn read_v18_op_resp(c: &mut Cursor<'_>) -> Result<OperationResponse, String> {
    c.enter_depth()?;
    let res = (|| {
        let op_code = c.read_u8()?;
        let return_code = c.read_le_i16()?;
        let debug_message = match read_v18_typed(c)? {
            PhotonValue::String(s) => Some(s),
            _ => None,
        };
        let params = read_v18_param_map(c)?;
        Ok(OperationResponse {
            op_code,
            return_code,
            debug_message,
            params,
        })
    })();
    c.leave_depth();
    res
}

fn read_v18_event(c: &mut Cursor<'_>) -> Result<EventData, String> {
    c.enter_depth()?;
    let res = (|| {
        let code = c.read_u8()?;
        let params = read_v18_param_map(c)?;
        Ok(EventData { code, params })
    })();
    c.leave_depth();
    res
}

fn v18_tag_consumes_zero_bytes(tag: u8) -> bool {
    matches!(
        tag,
        v18::UNKNOWN
            | v18::BOOLEAN_FALSE
            | v18::BOOLEAN_TRUE
            | v18::BYTE_ZERO
            | v18::SHORT_ZERO
            | v18::FLOAT_ZERO
            | v18::DOUBLE_ZERO
            | v18::INT_ZERO
            | v18::LONG_ZERO
    )
}

fn read_v18_typed(c: &mut Cursor<'_>) -> Result<PhotonValue, String> {
    let tag = c.read_u8()?;
    read_v18_value(c, tag)
}

fn read_v18_value(c: &mut Cursor<'_>, tag: u8) -> Result<PhotonValue, String> {
    c.enter_depth()?;
    let res = read_v18_value_inner(c, tag);
    c.leave_depth();
    res
}

fn read_v18_value_inner(c: &mut Cursor<'_>, tag: u8) -> Result<PhotonValue, String> {
    if tag >= v18::CUSTOM_SLIM_BASE {
        let code = tag - v18::CUSTOM_SLIM_BASE;
        let len = c.read_uvarint()? as usize;
        let bytes = c.read_bytes(len)?.to_vec();
        return Ok(PhotonValue::Custom(code, bytes));
    }
    if (tag & v18::ARRAY_BIT) != 0 {
        let elem_tag = tag & !v18::ARRAY_BIT;
        let len = c.read_uvarint()? as usize;
        return match elem_tag {
            v18::BYTE => Ok(PhotonValue::ByteArray(c.read_bytes(len)?.to_vec())),
            v18::BOOLEAN => {
                c.reserve_elements(len, 1)?;
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(c.read_u8()? != 0);
                }
                Ok(PhotonValue::BoolArray(items))
            }
            v18::SHORT => {
                c.reserve_elements(len, 2)?;
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(c.read_le_i16()?);
                }
                Ok(PhotonValue::ShortArray(items))
            }
            v18::FLOAT => {
                c.reserve_elements(len, 4)?;
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(c.read_le_f32()?);
                }
                Ok(PhotonValue::FloatArray(items))
            }
            v18::DOUBLE => {
                c.reserve_elements(len, 8)?;
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(c.read_le_f64()?);
                }
                Ok(PhotonValue::DoubleArray(items))
            }
            v18::STRING => {
                c.reserve_elements(len, 1)?;
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    let slen = c.read_uvarint()? as usize;
                    let sbytes = c.read_bytes(slen)?;
                    items.push(String::from_utf8_lossy(sbytes).into_owned());
                }
                Ok(PhotonValue::StringArray(items))
            }
            v18::COMPRESSED_INT | v18::INT1 | v18::INT2 | v18::INT_ZERO => {
                c.reserve_elements(len, 1)?;
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(c.read_zigzag_i32()?);
                }
                Ok(PhotonValue::IntArray(items))
            }
            v18::COMPRESSED_LONG | v18::L1 | v18::L2 | v18::LONG_ZERO => {
                c.reserve_elements(len, 1)?;
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(c.read_zigzag_i64()?);
                }
                Ok(PhotonValue::LongArray(items))
            }
            other => {
                let min_b = usize::from(!v18_tag_consumes_zero_bytes(other));
                c.reserve_elements(len, min_b)?;
                let mut items = Vec::with_capacity(len);
                for _ in 0..len {
                    items.push(read_v18_value(c, other)?);
                }
                Ok(PhotonValue::Array(other, items))
            }
        };
    }

    match tag {
        v18::UNKNOWN => Ok(PhotonValue::Null),
        v18::BOOLEAN => Ok(PhotonValue::Bool(c.read_u8()? != 0)),
        v18::BOOLEAN_FALSE => Ok(PhotonValue::Bool(false)),
        v18::BOOLEAN_TRUE => Ok(PhotonValue::Bool(true)),
        v18::BYTE => Ok(PhotonValue::Byte(c.read_u8()?)),
        v18::BYTE_ZERO => Ok(PhotonValue::Byte(0)),
        v18::SHORT => Ok(PhotonValue::Short(c.read_le_i16()?)),
        v18::SHORT_ZERO => Ok(PhotonValue::Short(0)),
        v18::FLOAT => Ok(PhotonValue::Float(c.read_le_f32()?)),
        v18::FLOAT_ZERO => Ok(PhotonValue::Float(0.0)),
        v18::DOUBLE => Ok(PhotonValue::Double(c.read_le_f64()?)),
        v18::DOUBLE_ZERO => Ok(PhotonValue::Double(0.0)),
        v18::STRING => {
            let len = c.read_uvarint()? as usize;
            let bytes = c.read_bytes(len)?;
            Ok(PhotonValue::String(
                String::from_utf8_lossy(bytes).into_owned(),
            ))
        }
        v18::COMPRESSED_INT => Ok(PhotonValue::Int(c.read_zigzag_i32()?)),
        v18::INT_ZERO => Ok(PhotonValue::Int(0)),
        v18::INT1 => Ok(PhotonValue::Int(i32::from(c.read_u8()?))),
        v18::INT1_NEG => Ok(PhotonValue::Int(-i32::from(c.read_u8()?))),
        v18::INT2 => Ok(PhotonValue::Int(i32::from(c.read_le_u16()?))),
        v18::INT2_NEG => Ok(PhotonValue::Int(-i32::from(c.read_le_u16()?))),
        v18::COMPRESSED_LONG => Ok(PhotonValue::Long(c.read_zigzag_i64()?)),
        v18::LONG_ZERO => Ok(PhotonValue::Long(0)),
        v18::L1 => Ok(PhotonValue::Long(i64::from(c.read_u8()?))),
        v18::L1_NEG => Ok(PhotonValue::Long(-i64::from(c.read_u8()?))),
        v18::L2 => Ok(PhotonValue::Long(i64::from(c.read_le_u16()?))),
        v18::L2_NEG => Ok(PhotonValue::Long(-i64::from(c.read_le_u16()?))),
        v18::CUSTOM => {
            let code = c.read_u8()?;
            let len = c.read_uvarint()? as usize;
            let bytes = c.read_bytes(len)?.to_vec();
            Ok(PhotonValue::Custom(code, bytes))
        }
        v18::HASHTABLE => {
            let count = c.read_uvarint()? as usize;
            c.reserve_elements(count, 2)?;
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                let k = read_v18_typed(c)?;
                let v = read_v18_typed(c)?;
                entries.push((k, v));
            }
            Ok(PhotonValue::Hashtable(entries))
        }
        v18::DICTIONARY => {
            let key_tag = c.read_u8()?;
            let val_tag = c.read_u8()?;
            let count = c.read_uvarint()? as usize;
            let key_min = if key_tag == v18::UNKNOWN {
                1
            } else {
                usize::from(!v18_tag_consumes_zero_bytes(key_tag))
            };
            let val_min = if val_tag == v18::UNKNOWN {
                1
            } else {
                usize::from(!v18_tag_consumes_zero_bytes(val_tag))
            };
            c.reserve_elements(count, key_min + val_min)?;
            let mut entries = Vec::with_capacity(count);
            for _ in 0..count {
                let k = if key_tag == v18::UNKNOWN {
                    read_v18_typed(c)?
                } else {
                    read_v18_value(c, key_tag)?
                };
                let v = if val_tag == v18::UNKNOWN {
                    read_v18_typed(c)?
                } else {
                    read_v18_value(c, val_tag)?
                };
                entries.push((k, v));
            }
            Ok(PhotonValue::Dictionary(key_tag, val_tag, entries))
        }
        v18::OBJECT_ARRAY => {
            let len = c.read_uvarint()? as usize;
            c.reserve_elements(len, 1)?;
            let mut items = Vec::with_capacity(len);
            for _ in 0..len {
                items.push(read_v18_typed(c)?);
            }
            Ok(PhotonValue::ObjectArray(items))
        }
        v18::OPERATION_REQUEST => Ok(PhotonValue::OperationRequest(read_v18_op_req(c)?)),
        v18::OPERATION_RESPONSE => Ok(PhotonValue::OperationResponse(read_v18_op_resp(c)?)),
        v18::EVENT_DATA => Ok(PhotonValue::EventData(read_v18_event(c)?)),
        other => Err(format!("unsupported V18 type tag {other}")),
    }
}

fn v18_tag_for(val: &PhotonValue) -> u8 {
    match val {
        PhotonValue::Null => v18::UNKNOWN,
        PhotonValue::Bool(_) => v18::BOOLEAN,
        PhotonValue::Byte(_) => v18::BYTE,
        PhotonValue::Short(_) => v18::SHORT,
        PhotonValue::Int(_) => v18::COMPRESSED_INT,
        PhotonValue::Long(_) => v18::COMPRESSED_LONG,
        PhotonValue::Float(_) => v18::FLOAT,
        PhotonValue::Double(_) => v18::DOUBLE,
        PhotonValue::String(_) => v18::STRING,
        PhotonValue::ByteArray(_) => v18::ARRAY_BIT | v18::BYTE,
        PhotonValue::IntArray(_) => v18::ARRAY_BIT | v18::COMPRESSED_INT,
        PhotonValue::LongArray(_) => v18::ARRAY_BIT | v18::COMPRESSED_LONG,
        PhotonValue::ShortArray(_) => v18::ARRAY_BIT | v18::SHORT,
        PhotonValue::FloatArray(_) => v18::ARRAY_BIT | v18::FLOAT,
        PhotonValue::DoubleArray(_) => v18::ARRAY_BIT | v18::DOUBLE,
        PhotonValue::BoolArray(_) => v18::ARRAY_BIT | v18::BOOLEAN,
        PhotonValue::StringArray(_) => v18::ARRAY_BIT | v18::STRING,
        PhotonValue::ObjectArray(_) => v18::OBJECT_ARRAY,
        PhotonValue::Array(elem_tag, _) => v18::ARRAY_BIT | (*elem_tag & 0x3F),
        PhotonValue::Hashtable(_) => v18::HASHTABLE,
        PhotonValue::Dictionary(_, _, _) => v18::DICTIONARY,
        PhotonValue::Custom(_, _) => v18::CUSTOM,
        PhotonValue::OperationRequest(_) => v18::OPERATION_REQUEST,
        PhotonValue::OperationResponse(_) => v18::OPERATION_RESPONSE,
        PhotonValue::EventData(_) => v18::EVENT_DATA,
    }
}

fn write_v18_typed(out: &mut Vec<u8>, val: &PhotonValue) {
    out.push(v18_tag_for(val));
    write_v18_untagged(out, val);
}

fn write_v18_untagged(out: &mut Vec<u8>, val: &PhotonValue) {
    match val {
        PhotonValue::Null => {}
        PhotonValue::Bool(v) => out.push(u8::from(*v)),
        PhotonValue::Byte(v) => out.push(*v),
        PhotonValue::Short(v) => out.extend_from_slice(&v.to_le_bytes()),
        PhotonValue::Int(v) => write_zigzag_i32(out, *v),
        PhotonValue::Long(v) => write_zigzag_i64(out, *v),
        PhotonValue::Float(v) => out.extend_from_slice(&v.to_le_bytes()),
        PhotonValue::Double(v) => out.extend_from_slice(&v.to_le_bytes()),
        PhotonValue::String(s) => {
            let bytes = s.as_bytes();
            write_uvarint(out, bytes.len() as u64);
            out.extend_from_slice(bytes);
        }
        PhotonValue::ByteArray(bytes) => {
            write_uvarint(out, bytes.len() as u64);
            out.extend_from_slice(bytes);
        }
        PhotonValue::IntArray(items) => {
            write_uvarint(out, items.len() as u64);
            for item in items {
                write_zigzag_i32(out, *item);
            }
        }
        PhotonValue::LongArray(items) => {
            write_uvarint(out, items.len() as u64);
            for item in items {
                write_zigzag_i64(out, *item);
            }
        }
        PhotonValue::ShortArray(items) => {
            write_uvarint(out, items.len() as u64);
            for item in items {
                out.extend_from_slice(&item.to_le_bytes());
            }
        }
        PhotonValue::FloatArray(items) => {
            write_uvarint(out, items.len() as u64);
            for item in items {
                out.extend_from_slice(&item.to_le_bytes());
            }
        }
        PhotonValue::DoubleArray(items) => {
            write_uvarint(out, items.len() as u64);
            for item in items {
                out.extend_from_slice(&item.to_le_bytes());
            }
        }
        PhotonValue::BoolArray(items) => {
            write_uvarint(out, items.len() as u64);
            for item in items {
                out.push(u8::from(*item));
            }
        }
        PhotonValue::StringArray(items) => {
            write_uvarint(out, items.len() as u64);
            for item in items {
                let bytes = item.as_bytes();
                write_uvarint(out, bytes.len() as u64);
                out.extend_from_slice(bytes);
            }
        }
        PhotonValue::ObjectArray(items) => {
            write_uvarint(out, items.len() as u64);
            for item in items {
                write_v18_typed(out, item);
            }
        }
        PhotonValue::Array(_elem_tag, items) => {
            write_uvarint(out, items.len() as u64);
            for item in items {
                write_v18_untagged(out, item);
            }
        }
        PhotonValue::Hashtable(entries) => {
            write_uvarint(out, entries.len() as u64);
            for (k, v) in entries {
                write_v18_typed(out, k);
                write_v18_typed(out, v);
            }
        }
        PhotonValue::Dictionary(k_tag, v_tag, entries) => {
            out.push(*k_tag);
            out.push(*v_tag);
            write_uvarint(out, entries.len() as u64);
            for (k, v) in entries {
                if *k_tag == v18::UNKNOWN {
                    write_v18_typed(out, k);
                } else {
                    write_v18_untagged(out, k);
                }
                if *v_tag == v18::UNKNOWN {
                    write_v18_typed(out, v);
                } else {
                    write_v18_untagged(out, v);
                }
            }
        }
        PhotonValue::Custom(code, bytes) => {
            out.push(*code);
            write_uvarint(out, bytes.len() as u64);
            out.extend_from_slice(bytes);
        }
        PhotonValue::OperationRequest(req) => write_v18_op_req(out, req),
        PhotonValue::OperationResponse(resp) => write_v18_op_resp(out, resp),
        PhotonValue::EventData(ev) => write_v18_event(out, ev),
    }
}

fn write_v18_params(out: &mut Vec<u8>, params: &ParamMap) {
    out.push(params.len().min(u8::MAX as usize) as u8);
    for (&k, v) in params.iter().take(u8::MAX as usize) {
        out.push(k);
        write_v18_typed(out, v);
    }
}

fn write_v18_op_req(out: &mut Vec<u8>, req: &OperationRequest) {
    out.push(req.op_code);
    write_v18_params(out, &req.params);
}

fn write_v18_op_resp(out: &mut Vec<u8>, resp: &OperationResponse) {
    out.push(resp.op_code);
    out.extend_from_slice(&resp.return_code.to_le_bytes());
    match &resp.debug_message {
        Some(msg) => {
            out.push(v18::STRING);
            write_v18_untagged(out, &PhotonValue::String(msg.clone()));
        }
        None => out.push(v18::UNKNOWN),
    }
    write_v18_params(out, &resp.params);
}

fn write_v18_event(out: &mut Vec<u8>, ev: &EventData) {
    out.push(ev.code);
    write_v18_params(out, &ev.params);
}

// ============================================================================
// Unified Envelope
// ============================================================================

/// Detects Photon wire protocol from an `InitRequest` header byte pair `(major, minor)`.
pub fn detect_protocol_from_init(raw: &[u8]) -> WireProtocol {
    if (raw.len() >= 4 && raw[2] == 1 && raw[3] >= 8) || (raw.len() >= 3 && raw[2] >= 0x18) {
        WireProtocol::GpBinaryV18
    } else {
        WireProtocol::GpBinaryV16
    }
}

pub fn decode_message(raw: &[u8], protocol: WireProtocol) -> Result<PhotonMessage, String> {
    if raw.first().copied() == Some(RAW_PING_MAGIC) && raw.len() >= 9 {
        let server_time = i32::from_be_bytes([raw[1], raw[2], raw[3], raw[4]]);
        let client_time = i32::from_be_bytes([raw[5], raw[6], raw[7], raw[8]]);
        return Ok(PhotonMessage::RawPing {
            server_time,
            client_time,
        });
    }

    if raw.len() < 2 || raw[0] != MAGIC {
        return Err(format!("invalid Photon magic header: len={}", raw.len()));
    }

    let msg_type = MessageType::from_u8(raw[1])
        .ok_or_else(|| format!("unknown Photon message type {}", raw[1]))?;

    match msg_type {
        MessageType::InitRequest => {
            let major = raw.get(2).copied().unwrap_or(1);
            let minor = raw.get(3).copied().unwrap_or(6);
            Ok(PhotonMessage::InitRequest {
                protocol_major: major,
                protocol_minor: minor,
                raw: raw.to_vec(),
            })
        }
        MessageType::InitResponse => Ok(PhotonMessage::InitResponse),
        MessageType::OperationRequest => {
            let mut c = Cursor::new(&raw[2..]);
            let req = match protocol {
                WireProtocol::GpBinaryV16 => read_v16_op_req(&mut c)?,
                WireProtocol::GpBinaryV18 => read_v18_op_req(&mut c)?,
            };
            Ok(PhotonMessage::OperationRequest(req))
        }
        MessageType::OperationResponse => {
            let mut c = Cursor::new(&raw[2..]);
            let resp = match protocol {
                WireProtocol::GpBinaryV16 => read_v16_op_resp(&mut c)?,
                WireProtocol::GpBinaryV18 => read_v18_op_resp(&mut c)?,
            };
            Ok(PhotonMessage::OperationResponse(resp))
        }
        MessageType::EventData => {
            let mut c = Cursor::new(&raw[2..]);
            let ev = match protocol {
                WireProtocol::GpBinaryV16 => read_v16_event(&mut c)?,
                WireProtocol::GpBinaryV18 => read_v18_event(&mut c)?,
            };
            Ok(PhotonMessage::EventData(ev))
        }
        MessageType::InternalOperationRequest => {
            let mut c = Cursor::new(&raw[2..]);
            let req = match protocol {
                WireProtocol::GpBinaryV16 => read_v16_op_req(&mut c)?,
                WireProtocol::GpBinaryV18 => read_v18_op_req(&mut c)?,
            };
            Ok(PhotonMessage::InternalOperationRequest(req))
        }
        MessageType::InternalOperationResponse => {
            let mut c = Cursor::new(&raw[2..]);
            let resp = match protocol {
                WireProtocol::GpBinaryV16 => read_v16_op_resp(&mut c)?,
                WireProtocol::GpBinaryV18 => read_v18_op_resp(&mut c)?,
            };
            Ok(PhotonMessage::InternalOperationResponse(resp))
        }
    }
}

pub fn encode_message(msg: &PhotonMessage, protocol: WireProtocol) -> Vec<u8> {
    let mut out = Vec::with_capacity(64);
    match msg {
        PhotonMessage::RawPing {
            server_time,
            client_time,
        } => {
            out.push(RAW_PING_MAGIC);
            out.extend_from_slice(&server_time.to_be_bytes());
            out.extend_from_slice(&client_time.to_be_bytes());
        }
        PhotonMessage::InitRequest { raw, .. } => {
            out.extend_from_slice(raw);
        }
        PhotonMessage::InitResponse => {
            out.push(MAGIC);
            out.push(MessageType::InitResponse as u8);
        }
        PhotonMessage::OperationRequest(req) => {
            out.push(MAGIC);
            out.push(MessageType::OperationRequest as u8);
            match protocol {
                WireProtocol::GpBinaryV16 => write_v16_op_req(&mut out, req),
                WireProtocol::GpBinaryV18 => write_v18_op_req(&mut out, req),
            }
        }
        PhotonMessage::OperationResponse(resp) => {
            out.push(MAGIC);
            out.push(MessageType::OperationResponse as u8);
            match protocol {
                WireProtocol::GpBinaryV16 => write_v16_op_resp(&mut out, resp),
                WireProtocol::GpBinaryV18 => write_v18_op_resp(&mut out, resp),
            }
        }
        PhotonMessage::EventData(ev) => {
            out.push(MAGIC);
            out.push(MessageType::EventData as u8);
            match protocol {
                WireProtocol::GpBinaryV16 => write_v16_event(&mut out, ev),
                WireProtocol::GpBinaryV18 => write_v18_event(&mut out, ev),
            }
        }
        PhotonMessage::InternalOperationRequest(req) => {
            out.push(MAGIC);
            out.push(MessageType::InternalOperationRequest as u8);
            match protocol {
                WireProtocol::GpBinaryV16 => write_v16_op_req(&mut out, req),
                WireProtocol::GpBinaryV18 => write_v18_op_req(&mut out, req),
            }
        }
        PhotonMessage::InternalOperationResponse(resp) => {
            out.push(MAGIC);
            out.push(MessageType::InternalOperationResponse as u8);
            match protocol {
                WireProtocol::GpBinaryV16 => write_v16_op_resp(&mut out, resp),
                WireProtocol::GpBinaryV18 => write_v18_op_resp(&mut out, resp),
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_v16_and_v18_operations() {
        let mut params = ParamMap::new();
        params.insert(255, PhotonValue::String("Room-Alpha".to_string()));
        params.insert(254, PhotonValue::Int(42));
        params.insert(
            248,
            PhotonValue::Hashtable(vec![
                (PhotonValue::Byte(255), PhotonValue::Byte(6)),
                (PhotonValue::Byte(254), PhotonValue::Bool(true)),
                (
                    PhotonValue::String("map".to_string()),
                    PhotonValue::String("Lobby".to_string()),
                ),
            ]),
        );
        params.insert(245, PhotonValue::ByteArray(vec![1, 2, 3, 250, 255]));
        params.insert(252, PhotonValue::IntArray(vec![1, 2, 3]));

        let req = PhotonMessage::OperationRequest(OperationRequest {
            op_code: 227,
            params,
        });

        for proto in [WireProtocol::GpBinaryV16, WireProtocol::GpBinaryV18] {
            let encoded = encode_message(&req, proto);
            let decoded = decode_message(&encoded, proto).expect("decode message");
            assert_eq!(decoded, req);
        }
    }

    #[test]
    fn roundtrip_op_response_and_event() {
        let mut params = ParamMap::new();
        params.insert(230, PhotonValue::String("127.0.0.1:5055".to_string()));
        params.insert(210, PhotonValue::StringArray(vec!["eu".to_string()]));
        let resp = PhotonMessage::OperationResponse(OperationResponse {
            op_code: 230,
            return_code: 0,
            debug_message: Some("ok".to_string()),
            params,
        });
        for proto in [WireProtocol::GpBinaryV16, WireProtocol::GpBinaryV18] {
            let enc = encode_message(&resp, proto);
            let dec = decode_message(&enc, proto).expect("decode response");
            assert_eq!(dec, resp);
        }
    }

    #[test]
    fn rejects_zero_byte_array_oom_and_deep_recursion() {
        // V16 OperationRequest with 1 param whose value is an ObjectArray (0x7A) of 5000 Nulls (0x2A), truncated after 1st element:
        // Actually craft V16 Byte array of length > remaining buffer or V18 array of UNKNOWN/NULL (0x00 | 0x40) with huge uvarint count.
        let v16_oom = [
            MAGIC,
            MessageType::OperationRequest as u8,
            227,  // op_code
            0x01, // param_count = 1
            0x01, // param key = 1
            v16::ARRAY,
            0xFF,
            0xFF, // len = 65535
            v16::NULL,
        ];
        assert!(decode_message(&v16_oom, WireProtocol::GpBinaryV16).is_err());

        let v18_oom = [
            MAGIC,
            MessageType::OperationRequest as u8,
            227,  // op_code
            0x01, // param_count = 1
            0x01, // param key = 1
            v18::ARRAY_BIT | v18::BOOLEAN_TRUE,
            0x81,
            0x20, // uvarint len = 4097 (> MAX_CONTAINER_LEN = 4096)
        ];
        assert!(decode_message(&v18_oom, WireProtocol::GpBinaryV18).is_err());

        // Deeply nested V18 Dictionaries exceeding MAX_DECODE_DEPTH = 32
        let mut deep = vec![MAGIC, MessageType::OperationRequest as u8, 227, 0x01, 0x01];
        for _ in 0..40 {
            deep.extend_from_slice(&[v18::DICTIONARY, v18::BYTE, v18::DICTIONARY, 0x01, 0x01]);
        }
        deep.push(v18::UNKNOWN);
        assert!(decode_message(&deep, WireProtocol::GpBinaryV18).is_err());
    }
}
