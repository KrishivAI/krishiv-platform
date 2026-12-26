// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! Protobuf fields as bytes. A graph is changed field by field and everything else keeps its bytes, so nothing the
//! platform has no name for is lost on the way.

use super::Refusal;

/// The bytes of one field, without its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Value<'a> {
    /// A string, a message or bytes.
    Bytes(&'a [u8]),
    /// A variable-length number.
    Number(u64),
    /// A number of fixed length.
    Fixed,
}

/// One field of a message.
#[derive(Debug, Clone, Copy)]
pub(super) struct Field<'a> {
    pub(super) number: u32,
    pub(super) value: Value<'a>,
    /// The field with its key, as it was sent.
    pub(super) raw: &'a [u8],
}

impl<'a> Field<'a> {
    /// The content of a string, a message or bytes.
    pub(super) fn bytes(&self) -> Result<&'a [u8], Refusal> {
        match self.value {
            Value::Bytes(bytes) => Ok(bytes),
            Value::Number(_) | Value::Fixed => Err(malformed()),
        }
    }

    /// The content of a string.
    pub(super) fn text(&self) -> Result<&'a str, Refusal> {
        std::str::from_utf8(self.bytes()?).map_err(|_| malformed())
    }
}

fn malformed() -> Refusal {
    Refusal::new("its registered plan is not a valid message")
}

/// The fields of `message`, in the order they were sent.
pub(super) fn fields(message: &[u8]) -> Result<Vec<Field<'_>>, Refusal> {
    let mut found = Vec::new();
    let mut rest = message;
    while !rest.is_empty() {
        let start = rest;
        let (key, after) = varint(rest)?;
        let number = u32::try_from(key >> 3).map_err(|_| malformed())?;
        if number == 0 {
            return Err(malformed());
        }
        let (value, after) = match key & 7 {
            0 => {
                let (value, after) = varint(after)?;
                (Value::Number(value), after)
            }
            1 => (Value::Fixed, skip(after, 8)?.1),
            2 => {
                let (length, after) = varint(after)?;
                let length = usize::try_from(length).map_err(|_| malformed())?;
                let (bytes, after) = skip(after, length)?;
                (Value::Bytes(bytes), after)
            }
            5 => (Value::Fixed, skip(after, 4)?.1),
            _ => return Err(malformed()),
        };
        let raw = start
            .get(..start.len() - after.len())
            .ok_or_else(malformed)?;
        found.push(Field { number, value, raw });
        rest = after;
    }
    Ok(found)
}

fn skip(bytes: &[u8], length: usize) -> Result<(&[u8], &[u8]), Refusal> {
    bytes.split_at_checked(length).ok_or_else(malformed)
}

fn varint(bytes: &[u8]) -> Result<(u64, &[u8]), Refusal> {
    let mut value = 0_u64;
    for (index, byte) in bytes.iter().take(10).enumerate() {
        let part = u64::from(byte & 0x7f);
        // The tenth byte holds one bit.
        if index == 9 && part > 1 {
            return Err(malformed());
        }
        value |= part << (7 * index);
        if byte & 0x80 == 0 {
            return Ok((value, bytes.get(index + 1..).unwrap_or_default()));
        }
    }
    Err(malformed())
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    loop {
        let byte = value.to_le_bytes()[0] & 0x7f;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// Appends a string, a message or bytes.
pub(super) fn put_bytes(out: &mut Vec<u8>, number: u32, bytes: &[u8]) {
    put_varint(out, u64::from(number) << 3 | 2);
    put_varint(out, bytes.len() as u64);
    out.extend_from_slice(bytes);
}

/// Appends a variable-length number.
pub(super) fn put_number(out: &mut Vec<u8>, number: u32, value: u64) {
    put_varint(out, u64::from(number) << 3);
    put_varint(out, value);
}

/// Appends a double.
pub(super) fn put_double(out: &mut Vec<u8>, number: u32, value: f64) {
    put_varint(out, u64::from(number) << 3 | 1);
    out.extend_from_slice(&value.to_le_bytes());
}

/// A message of one field.
pub(super) fn message(number: u32, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 8);
    put_bytes(&mut out, number, bytes);
    out
}
