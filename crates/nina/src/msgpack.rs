//! Minimal, zero-dependency `MessagePack` codec supporting Neovim EXT handles.
//!
//! Neovim RPC encodes Buffer (`type_id = 0`), Window (`type_id = 1`), and Tabpage
//! (`type_id = 2`) handles as `MessagePack` EXT values whose payload is a `MessagePack`-encoded
//! integer (`runtime/doc/api.txt`).

use std::io::{self, Cursor, Read};

/// Generic `MessagePack` value used on the Neovim RPC wire.
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    /// `nil`
    Nil,
    /// Boolean value.
    Bool(bool),
    /// Signed 64-bit integer.
    Int(i64),
    /// Unsigned 64-bit integer.
    Uint(u64),
    /// IEEE-754 64-bit floating-point number.
    Float(f64),
    /// UTF-8 string.
    Str(String),
    /// Raw binary bytes.
    Bin(Vec<u8>),
    /// Ordered array of values.
    Array(Vec<Value>),
    /// Ordered key-value map entries.
    Map(Vec<(Value, Value)>),
    /// `MessagePack` extension value (used by Neovim for Buffer/Window/Tabpage handles).
    Ext {
        /// Extension type code (`0` = Buffer, `1` = Window, `2` = Tabpage in Neovim).
        type_id: i8,
        /// Raw extension payload bytes.
        data: Vec<u8>,
    },
}

impl Value {
    /// Returns the integer value if this is an `Int` or `Uint` fitting in `i64`.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(v) => Some(*v),
            Self::Uint(v) => i64::try_from(*v).ok(),
            _ => None,
        }
    }

    /// Returns the unsigned integer value if this is a non-negative `Int` or `Uint`.
    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Uint(v) => Some(*v),
            Self::Int(v) => u64::try_from(*v).ok(),
            _ => None,
        }
    }

    /// Returns the unsigned 32-bit integer value if this fits in `u32`.
    pub fn as_u32(&self) -> Option<u32> {
        self.as_u64().and_then(|v| u32::try_from(v).ok())
    }

    /// Returns the signed 32-bit integer value if this fits in `i32`.
    pub fn as_i32(&self) -> Option<i32> {
        self.as_i64().and_then(|v| i32::try_from(v).ok())
    }

    /// Returns the floating-point value for `Float`, `Int`, or `Uint`.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(v) => Some(*v),
            Self::Int(v) => {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "Neovim anchor coordinates are small integers represented as f64"
                )]
                let f = *v as f64;
                Some(f)
            }
            Self::Uint(v) => {
                #[expect(
                    clippy::cast_precision_loss,
                    reason = "Neovim anchor coordinates are small integers represented as f64"
                )]
                let f = *v as f64;
                Some(f)
            }
            _ => None,
        }
    }

    /// Returns the boolean value if `Bool`.
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(v) => Some(*v),
            _ => None,
        }
    }

    /// Returns the string slice if `Str`.
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// Returns the string slice for `Str`, or lossy UTF-8 string for `Bin`.
    pub fn as_string_lossy(&self) -> Option<String> {
        match self {
            Self::Str(s) => Some(s.clone()),
            Self::Bin(b) => Some(String::from_utf8_lossy(b).into_owned()),
            _ => None,
        }
    }

    /// Returns slice of elements if `Array`.
    pub fn as_array(&self) -> Option<&[Value]> {
        match self {
            Self::Array(a) => Some(a.as_slice()),
            _ => None,
        }
    }

    /// Returns map entries if `Map`.
    pub fn as_map(&self) -> Option<&[(Value, Value)]> {
        match self {
            Self::Map(m) => Some(m.as_slice()),
            _ => None,
        }
    }

    /// Looks up a string key in a `Map`.
    pub fn map_get(&self, key: &str) -> Option<&Value> {
        self.as_map()?.iter().find_map(|(k, v)| {
            if k.as_str() == Some(key) {
                Some(v)
            } else {
                None
            }
        })
    }

    /// Extracts a Neovim integer handle from either an integer or a Neovim EXT payload.
    pub fn as_nvim_handle(&self) -> Option<i64> {
        if let Some(i) = self.as_i64() {
            return Some(i);
        }
        if let Self::Ext { data, .. } = self {
            let mut cursor = Cursor::new(data.as_slice());
            if let Ok(inner) = decode(&mut cursor) {
                return inner.as_i64();
            }
        }
        None
    }
}

/// Encodes `value` into `MessagePack` bytes appended to `out`.
pub fn encode(value: &Value, out: &mut Vec<u8>) {
    match value {
        Value::Nil => out.push(0xc0),
        Value::Bool(false) => out.push(0xc2),
        Value::Bool(true) => out.push(0xc3),
        Value::Uint(v) => encode_uint(*v, out),
        Value::Int(v) => {
            if let Ok(u) = u64::try_from(*v) {
                encode_uint(u, out);
            } else if let Ok(n) = i8::try_from(*v) {
                if n >= -32 {
                    out.extend_from_slice(&n.to_be_bytes());
                } else {
                    out.push(0xd0);
                    out.extend_from_slice(&n.to_be_bytes());
                }
            } else if let Ok(n) = i16::try_from(*v) {
                out.push(0xd1);
                out.extend_from_slice(&n.to_be_bytes());
            } else if let Ok(n) = i32::try_from(*v) {
                out.push(0xd2);
                out.extend_from_slice(&n.to_be_bytes());
            } else {
                out.push(0xd3);
                out.extend_from_slice(&v.to_be_bytes());
            }
        }
        Value::Float(v) => {
            out.push(0xcb);
            out.extend_from_slice(&v.to_be_bytes());
        }
        Value::Str(s) => {
            let bytes = s.as_bytes();
            let len = bytes.len();
            if let Ok(n) = u8::try_from(len) {
                if n <= 31 {
                    out.push(0xa0 | n);
                } else {
                    out.push(0xd9);
                    out.push(n);
                }
            } else if let Ok(n) = u16::try_from(len) {
                out.push(0xda);
                out.extend_from_slice(&n.to_be_bytes());
            } else {
                let n = u32::try_from(len).unwrap_or(u32::MAX);
                out.push(0xdb);
                out.extend_from_slice(&n.to_be_bytes());
            }
            out.extend_from_slice(bytes);
        }
        Value::Bin(bytes) => {
            let len = bytes.len();
            if let Ok(n) = u8::try_from(len) {
                out.push(0xc4);
                out.push(n);
            } else if let Ok(n) = u16::try_from(len) {
                out.push(0xc5);
                out.extend_from_slice(&n.to_be_bytes());
            } else {
                let n = u32::try_from(len).unwrap_or(u32::MAX);
                out.push(0xc6);
                out.extend_from_slice(&n.to_be_bytes());
            }
            out.extend_from_slice(bytes);
        }
        Value::Array(items) => {
            let len = items.len();
            if let Ok(n) = u8::try_from(len)
                && n <= 15
            {
                out.push(0x90 | n);
            } else if let Ok(n) = u16::try_from(len) {
                out.push(0xdc);
                out.extend_from_slice(&n.to_be_bytes());
            } else {
                let n = u32::try_from(len).unwrap_or(u32::MAX);
                out.push(0xdd);
                out.extend_from_slice(&n.to_be_bytes());
            }
            for item in items {
                encode(item, out);
            }
        }
        Value::Map(entries) => {
            let len = entries.len();
            if let Ok(n) = u8::try_from(len)
                && n <= 15
            {
                out.push(0x80 | n);
            } else if let Ok(n) = u16::try_from(len) {
                out.push(0xde);
                out.extend_from_slice(&n.to_be_bytes());
            } else {
                let n = u32::try_from(len).unwrap_or(u32::MAX);
                out.push(0xdf);
                out.extend_from_slice(&n.to_be_bytes());
            }
            for (k, v) in entries {
                encode(k, out);
                encode(v, out);
            }
        }
        Value::Ext { type_id, data } => {
            let len = data.len();
            match len {
                1 => out.push(0xd4),
                2 => out.push(0xd5),
                4 => out.push(0xd6),
                8 => out.push(0xd7),
                16 => out.push(0xd8),
                _ => {
                    if let Ok(n) = u8::try_from(len) {
                        out.push(0xc7);
                        out.push(n);
                    } else if let Ok(n) = u16::try_from(len) {
                        out.push(0xc8);
                        out.extend_from_slice(&n.to_be_bytes());
                    } else {
                        let n = u32::try_from(len).unwrap_or(u32::MAX);
                        out.push(0xc9);
                        out.extend_from_slice(&n.to_be_bytes());
                    }
                }
            }
            out.extend_from_slice(&type_id.to_be_bytes());
            out.extend_from_slice(data);
        }
    }
}

/// Decodes one `MessagePack` [`Value`] from `reader`.
///
/// # Errors
/// Returns an `io::Error` if `reader` hits EOF or yields an invalid `MessagePack` tag (`0xc1`).
pub fn decode<R: Read>(reader: &mut R) -> io::Result<Value> {
    let mut tag_buf = [0u8; 1];
    reader.read_exact(&mut tag_buf)?;
    let tag = tag_buf[0];

    match tag {
        0x00..=0x7f => Ok(Value::Uint(u64::from(tag))),
        0x80..=0x8f => decode_map(reader, usize::from(tag & 0x0f)),
        0x90..=0x9f => decode_array(reader, usize::from(tag & 0x0f)),
        0xa0..=0xbf => decode_str(reader, usize::from(tag & 0x1f)),
        0xc0 => Ok(Value::Nil),
        0xc2 => Ok(Value::Bool(false)),
        0xc3 => Ok(Value::Bool(true)),
        0xc4 => {
            let len = usize::from(read_u8(reader)?);
            decode_bin(reader, len)
        }
        0xc5 => {
            let len = usize::from(read_u16(reader)?);
            decode_bin(reader, len)
        }
        0xc6 => {
            let len = read_u32(reader)? as usize;
            decode_bin(reader, len)
        }
        0xc7 => {
            let len = usize::from(read_u8(reader)?);
            decode_ext(reader, len)
        }
        0xc8 => {
            let len = usize::from(read_u16(reader)?);
            decode_ext(reader, len)
        }
        0xc9 => {
            let len = read_u32(reader)? as usize;
            decode_ext(reader, len)
        }
        0xca => {
            let mut b = [0u8; 4];
            reader.read_exact(&mut b)?;
            Ok(Value::Float(f64::from(f32::from_be_bytes(b))))
        }
        0xcb => {
            let mut b = [0u8; 8];
            reader.read_exact(&mut b)?;
            Ok(Value::Float(f64::from_be_bytes(b)))
        }
        0xcc => Ok(Value::Uint(u64::from(read_u8(reader)?))),
        0xcd => Ok(Value::Uint(u64::from(read_u16(reader)?))),
        0xce => Ok(Value::Uint(u64::from(read_u32(reader)?))),
        0xcf => Ok(Value::Uint(read_u64(reader)?)),
        0xd0 => Ok(Value::Int(i64::from(read_i8(reader)?))),
        0xd1 => Ok(Value::Int(i64::from(read_i16(reader)?))),
        0xd2 => Ok(Value::Int(i64::from(read_i32(reader)?))),
        0xd3 => Ok(Value::Int(read_i64(reader)?)),
        0xd4 => decode_ext(reader, 1),
        0xd5 => decode_ext(reader, 2),
        0xd6 => decode_ext(reader, 4),
        0xd7 => decode_ext(reader, 8),
        0xd8 => decode_ext(reader, 16),
        0xd9 => {
            let len = usize::from(read_u8(reader)?);
            decode_str(reader, len)
        }
        0xda => {
            let len = usize::from(read_u16(reader)?);
            decode_str(reader, len)
        }
        0xdb => {
            let len = read_u32(reader)? as usize;
            decode_str(reader, len)
        }
        0xdc => {
            let len = usize::from(read_u16(reader)?);
            decode_array(reader, len)
        }
        0xdd => {
            let len = read_u32(reader)? as usize;
            decode_array(reader, len)
        }
        0xde => {
            let len = usize::from(read_u16(reader)?);
            decode_map(reader, len)
        }
        0xdf => {
            let len = read_u32(reader)? as usize;
            decode_map(reader, len)
        }
        0xe0..=0xff => Ok(Value::Int(i64::from(i8::from_be_bytes([tag])))),
        0xc1 => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid MessagePack tag 0xc1",
        )),
    }
}

fn encode_uint(v: u64, out: &mut Vec<u8>) {
    if let Ok(n) = u8::try_from(v) {
        if n <= 0x7f {
            out.push(n);
        } else {
            out.push(0xcc);
            out.push(n);
        }
    } else if let Ok(n) = u16::try_from(v) {
        out.push(0xcd);
        out.extend_from_slice(&n.to_be_bytes());
    } else if let Ok(n) = u32::try_from(v) {
        out.push(0xce);
        out.extend_from_slice(&n.to_be_bytes());
    } else {
        out.push(0xcf);
        out.extend_from_slice(&v.to_be_bytes());
    }
}

fn read_u8<R: Read>(r: &mut R) -> io::Result<u8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(b[0])
}

fn read_i8<R: Read>(r: &mut R) -> io::Result<i8> {
    let mut b = [0u8; 1];
    r.read_exact(&mut b)?;
    Ok(i8::from_be_bytes(b))
}

fn read_u16<R: Read>(r: &mut R) -> io::Result<u16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(u16::from_be_bytes(b))
}

fn read_i16<R: Read>(r: &mut R) -> io::Result<i16> {
    let mut b = [0u8; 2];
    r.read_exact(&mut b)?;
    Ok(i16::from_be_bytes(b))
}

fn read_u32<R: Read>(r: &mut R) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}

fn read_i32<R: Read>(r: &mut R) -> io::Result<i32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(i32::from_be_bytes(b))
}

fn read_u64<R: Read>(r: &mut R) -> io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_be_bytes(b))
}

fn read_i64<R: Read>(r: &mut R) -> io::Result<i64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(i64::from_be_bytes(b))
}

fn decode_str<R: Read>(r: &mut R, len: usize) -> io::Result<Value> {
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    match String::from_utf8(buf) {
        Ok(s) => Ok(Value::Str(s)),
        Err(e) => Ok(Value::Bin(e.into_bytes())),
    }
}

fn decode_bin<R: Read>(r: &mut R, len: usize) -> io::Result<Value> {
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(Value::Bin(buf))
}

fn decode_array<R: Read>(r: &mut R, len: usize) -> io::Result<Value> {
    let mut out = Vec::with_capacity(len.min(1024));
    for _ in 0..len {
        out.push(decode(r)?);
    }
    Ok(Value::Array(out))
}

fn decode_map<R: Read>(r: &mut R, len: usize) -> io::Result<Value> {
    let mut out = Vec::with_capacity(len.min(1024));
    for _ in 0..len {
        let k = decode(r)?;
        let v = decode(r)?;
        out.push((k, v));
    }
    Ok(Value::Map(out))
}

fn decode_ext<R: Read>(r: &mut R, len: usize) -> io::Result<Value> {
    let type_id = read_i8(r)?;
    let mut data = vec![0u8; len];
    r.read_exact(&mut data)?;
    Ok(Value::Ext { type_id, data })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_scalars_containers_and_nvim_ext_handle() {
        let mut handle_bytes = Vec::new();
        encode(&Value::Uint(1001), &mut handle_bytes);

        let sample = Value::Array(vec![
            Value::Nil,
            Value::Bool(true),
            Value::Bool(false),
            Value::Int(-1),
            Value::Int(-100_000),
            Value::Uint(0),
            Value::Uint(70_000),
            Value::Float(1.5),
            Value::Str("nina界Z".into()),
            Value::Bin(vec![0xff, 0x00, 0xfe]),
            Value::Map(vec![(Value::Str("rgb".into()), Value::Bool(true))]),
            Value::Ext {
                type_id: 1,
                data: handle_bytes,
            },
        ]);

        let mut encoded = Vec::new();
        encode(&sample, &mut encoded);

        let mut cursor = Cursor::new(encoded.as_slice());
        let decoded = decode(&mut cursor).unwrap();
        assert_eq!(decoded, sample);

        let arr = decoded.as_array().unwrap();
        assert_eq!(arr[11].as_nvim_handle(), Some(1001));
    }
}
