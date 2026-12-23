// SPDX-License-Identifier: AGPL-3.0-only
// Copyright 2026 Krishiv AI
//! A reader of Avro object container files, for the manifest lists and manifests step 5 reads. The files are a
//! **client's**: every length, count and nesting level is checked before it is believed. Memory is bounded by one
//! block ([`MAX_BLOCK`]), the whole file by [`MAX_DECODED`] decoded bytes and [`MAX_VALUES`] values (an array of
//! `null` takes no bytes, so bytes alone bound nothing). Codecs: `null` and `deflate`, Iceberg's default for
//! metadata; another codec is refused by name.

use std::collections::HashMap;

use serde_json::Value as Json;

/// The decoded size of one block, at most.
pub const MAX_BLOCK: usize = 64 << 20;
/// The decoded size of all blocks of a file, at most.
pub const MAX_DECODED: usize = 256 << 20;
/// The values decoded from a file, at most.
pub const MAX_VALUES: u64 = 64_000_000;
/// The values in one record of the file, at most: what a nested record holds in memory.
pub const MAX_RECORD_VALUES: u64 = 1_000_000;
/// The nesting of a value, at most.
const MAX_DEPTH: usize = 32;
/// The nodes of a schema, at most.
const MAX_NODES: usize = 100_000;

/// Why a file is not read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AvroError {
    /// Not a well-formed container file.
    #[error("not a well-formed Avro file: {0}")]
    Malformed(&'static str),
    /// A codec this reader does not have.
    #[error("the Avro codec `{0}` is not supported (use `null` or `deflate`)")]
    Codec(String),
    /// Larger than this reader's bounds.
    #[error("the Avro file is past the reader's limit: {0}")]
    TooLarge(&'static str),
}

type Result<T> = std::result::Result<T, AvroError>;

/// A field of a record.
#[derive(Debug, Clone)]
pub struct Field {
    /// The field's name.
    pub name: String,
    /// Iceberg's `field-id`, when it carries one.
    pub id: Option<i64>,
    /// Whether the field declares `aliases` (a second name a reader may resolve by).
    pub aliased: bool,
    /// The field's schema, an index into [`Schema`].
    pub node: usize,
}

/// A schema node.
#[derive(Debug, Clone)]
pub enum Node {
    /// `null`.
    Null,
    /// `boolean`.
    Bool,
    /// `int`, `long` or an `enum`'s index.
    Long,
    /// `float` (4 bytes) or `double` (8), or a `fixed`.
    Fixed(usize),
    /// `bytes` or `string`.
    Bytes,
    /// An array of the item's node.
    Array(usize),
    /// A map to the value's node.
    Map(usize),
    /// A union of branches.
    Union(Vec<usize>),
    /// A record.
    Record(Vec<Field>),
}

/// A writer's schema: nodes in an arena, so that a named type can refer to itself.
#[derive(Debug)]
pub struct Schema {
    nodes: Vec<Node>,
    root: usize,
}

impl Schema {
    /// The root node.
    #[must_use]
    pub fn root(&self) -> &Node {
        &self.nodes[self.root]
    }

    /// The node, through a `[null, T]` union to `T`. A union of two types other than `null` stays itself: a value
    /// of it may be either.
    #[must_use]
    pub fn optional(&self, node: usize) -> &Node {
        let Node::Union(branches) = &self.nodes[node] else {
            return &self.nodes[node];
        };
        let mut others = branches
            .iter()
            .map(|i| &self.nodes[*i])
            .filter(|n| !matches!(n, Node::Null));
        match (others.next(), others.next()) {
            (Some(only), None) => only,
            _ => &self.nodes[node],
        }
    }

    fn parse(json: &Json) -> Result<Self> {
        let mut p = Parser {
            nodes: Vec::new(),
            names: HashMap::new(),
        };
        let root = p.node(json, "")?;
        Ok(Self {
            nodes: p.nodes,
            root,
        })
    }
}

struct Parser {
    nodes: Vec<Node>,
    names: HashMap<String, usize>,
}

impl Parser {
    fn push(&mut self, node: Node) -> Result<usize> {
        if self.nodes.len() >= MAX_NODES {
            return Err(AvroError::TooLarge("schema"));
        }
        self.nodes.push(node);
        Ok(self.nodes.len() - 1)
    }

    fn full(name: &str, ns: &str) -> String {
        if name.contains('.') || ns.is_empty() {
            name.to_owned()
        } else {
            format!("{ns}.{name}")
        }
    }

    /// Reserves a named type's node before its fields are read (it may refer to itself).
    fn define(&mut self, json: &Json, ns: &str) -> Result<(usize, String)> {
        let name = json["name"]
            .as_str()
            .ok_or(AvroError::Malformed("a named type without a name"))?;
        let full = Self::full(name, json["namespace"].as_str().unwrap_or(ns));
        let inner = full.rsplit_once('.').map_or("", |(n, _)| n).to_owned();
        let id = self.push(Node::Null)?;
        if self.names.insert(full, id).is_some() {
            return Err(AvroError::Malformed("a type defined twice"));
        }
        Ok((id, inner))
    }

    fn node(&mut self, json: &Json, ns: &str) -> Result<usize> {
        match json {
            Json::String(s) => self.named(s, ns),
            Json::Array(branches) => {
                let ids = branches
                    .iter()
                    .map(|b| self.node(b, ns))
                    .collect::<Result<Vec<_>>>()?;
                self.push(Node::Union(ids))
            }
            Json::Object(_) => self.object(json, ns),
            _ => Err(AvroError::Malformed("a schema of another JSON type")),
        }
    }

    fn named(&mut self, name: &str, ns: &str) -> Result<usize> {
        let node = match name {
            "null" => Node::Null,
            "boolean" => Node::Bool,
            "int" | "long" => Node::Long,
            "float" => Node::Fixed(4),
            "double" => Node::Fixed(8),
            "bytes" | "string" => Node::Bytes,
            other => {
                return self
                    .names
                    .get(&Self::full(other, ns))
                    .or_else(|| self.names.get(other))
                    .copied()
                    .ok_or(AvroError::Malformed("an unknown type"));
            }
        };
        self.push(node)
    }

    fn object(&mut self, json: &Json, ns: &str) -> Result<usize> {
        let Some(kind) = json["type"].as_str() else {
            return self.node(&json["type"], ns);
        };
        match kind {
            "array" => {
                let item = self.node(&json["items"], ns)?;
                self.push(Node::Array(item))
            }
            "map" => {
                let value = self.node(&json["values"], ns)?;
                self.push(Node::Map(value))
            }
            "fixed" => {
                let (id, _) = self.define(json, ns)?;
                let size = json["size"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or(AvroError::Malformed("a fixed without a size"))?;
                self.nodes[id] = Node::Fixed(size);
                Ok(id)
            }
            "enum" => {
                let (id, _) = self.define(json, ns)?;
                self.nodes[id] = Node::Long;
                Ok(id)
            }
            "record" => self.record(json, ns),
            other => self.named(other, ns),
        }
    }

    fn record(&mut self, json: &Json, ns: &str) -> Result<usize> {
        let (id, inner) = self.define(json, ns)?;
        let list = json["fields"]
            .as_array()
            .ok_or(AvroError::Malformed("a record without fields"))?;
        let mut fields: Vec<Field> = Vec::with_capacity(list.len());
        let mut seen = std::collections::HashSet::new();
        for f in list {
            let name = f["name"]
                .as_str()
                .ok_or(AvroError::Malformed("a field without a name"))?;
            if !seen.insert(name) {
                return Err(AvroError::Malformed("a field named twice"));
            }
            fields.push(Field {
                name: name.to_owned(),
                id: f["field-id"].as_i64(),
                aliased: !f["aliases"].is_null(),
                node: self.node(&f["type"], &inner)?,
            });
        }
        self.nodes[id] = Node::Record(fields);
        Ok(id)
    }
}

/// A decoded value. Only what step 5 looks at is kept; arrays, maps and fixed values are read past.
#[derive(Debug, PartialEq)]
pub enum Value<'a> {
    /// `null`.
    Null,
    /// An integer.
    Long(i64),
    /// `bytes` or `string`.
    Bytes(&'a [u8]),
    /// A record's values, in the schema's order.
    Record(Vec<Value<'a>>),
    /// A value of another type.
    Other,
}

struct Cursor<'a> {
    rest: &'a [u8],
}

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (head, tail) = self
            .rest
            .split_at_checked(n)
            .ok_or(AvroError::Malformed("it ends early"))?;
        self.rest = tail;
        Ok(head)
    }

    fn long(&mut self) -> Result<i64> {
        let mut raw: u64 = 0;
        for shift in 0..10u32 {
            let b = self.take(1)?[0];
            if shift == 9 && b > 1 {
                return Err(AvroError::Malformed("a number past 64 bits"));
            }
            raw |= u64::from(b & 0x7f) << (shift * 7);
            if b & 0x80 == 0 {
                return Ok((raw >> 1).cast_signed() ^ -(raw & 1).cast_signed());
            }
        }
        Err(AvroError::Malformed("a number past 64 bits"))
    }

    fn length(&mut self) -> Result<usize> {
        usize::try_from(self.long()?).map_err(|_| AvroError::Malformed("a negative length"))
    }

    fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = self.length()?;
        self.take(n)
    }

    /// The item count of the next array or map block (0 ends it); a negative count carries the block's size.
    fn count(&mut self) -> Result<u64> {
        let n = self.long()?;
        if n < 0 {
            self.length()?;
        }
        Ok(n.unsigned_abs())
    }
}

struct Decoder<'s> {
    schema: &'s Schema,
    values: u64,
    record_values: u64,
}

impl Decoder<'_> {
    fn decode<'a>(&mut self, node: usize, c: &mut Cursor<'a>, depth: usize) -> Result<Value<'a>> {
        self.values += 1;
        self.record_values += 1;
        if self.values > MAX_VALUES || self.record_values > MAX_RECORD_VALUES {
            return Err(AvroError::TooLarge("values"));
        }
        if depth > MAX_DEPTH {
            return Err(AvroError::TooLarge("nesting"));
        }
        let schema = self.schema;
        Ok(match &schema.nodes[node] {
            Node::Null => Value::Null,
            Node::Bool => {
                c.take(1)?;
                Value::Other
            }
            Node::Long => Value::Long(c.long()?),
            Node::Fixed(n) => {
                c.take(*n)?;
                Value::Other
            }
            Node::Bytes => Value::Bytes(c.bytes()?),
            Node::Array(item) => loop {
                let n = c.count()?;
                if n == 0 {
                    break Value::Other;
                }
                for _ in 0..n {
                    self.decode(*item, c, depth + 1)?;
                }
            },
            Node::Map(value) => loop {
                let n = c.count()?;
                if n == 0 {
                    break Value::Other;
                }
                for _ in 0..n {
                    c.bytes()?;
                    self.decode(*value, c, depth + 1)?;
                }
            },
            Node::Union(branches) => {
                let branch = *branches
                    .get(c.length()?)
                    .ok_or(AvroError::Malformed("a union branch that does not exist"))?;
                self.decode(branch, c, depth + 1)?
            }
            // A plain loop, with the room taken once: a `collect` here is inlined or not as the rest of the crate
            // changes, and a manifest read costs a tenth more when it is not. The cap bounds what a file's own
            // schema can ask for at each level of nesting.
            Node::Record(fields) => {
                let mut values = Vec::with_capacity(fields.len().min(64));
                for f in fields {
                    values.push(self.decode(f.node, c, depth + 1)?);
                }
                Value::Record(values)
            }
        })
    }
}

/// An opened container file: its schema, and the blocks still to decode.
#[derive(Debug)]
pub struct Container<'a> {
    schema: Schema,
    deflate: bool,
    sync: [u8; 16],
    body: &'a [u8],
}

impl<'a> Container<'a> {
    /// Reads the header.
    ///
    /// # Errors
    /// [`AvroError`] when the header is malformed or names a codec this reader does not have.
    pub fn open(file: &'a [u8]) -> Result<Self> {
        let mut c = Cursor { rest: file };
        if c.take(4)? != b"Obj\x01" {
            return Err(AvroError::Malformed("no Avro magic"));
        }
        let (mut schema, mut codec) = (None, None);
        loop {
            let n = c.count()?;
            if n == 0 {
                break;
            }
            for _ in 0..n {
                let key = c.bytes()?;
                let value = c.bytes()?;
                let slot = match key {
                    b"avro.schema" => &mut schema,
                    b"avro.codec" => &mut codec,
                    _ => continue,
                };
                if slot.replace(value).is_some() {
                    return Err(AvroError::Malformed("a header key given twice"));
                }
            }
        }
        let deflate = match codec {
            None | Some(b"null") => false,
            Some(b"deflate") => true,
            Some(other) => {
                let name: String = String::from_utf8_lossy(other).chars().take(32).collect();
                return Err(AvroError::Codec(name));
            }
        };
        let schema = schema.ok_or(AvroError::Malformed("no schema"))?;
        let json: Json = serde_json::from_slice(schema)
            .map_err(|_| AvroError::Malformed("a schema that is not JSON"))?;
        let mut sync = [0; 16];
        sync.copy_from_slice(c.take(16)?);
        Ok(Self {
            schema: Schema::parse(&json)?,
            deflate,
            sync,
            body: c.rest,
        })
    }

    /// The writer's schema.
    #[must_use]
    pub fn schema(&self) -> &Schema {
        &self.schema
    }

    /// Decodes every value of the file, in order.
    ///
    /// # Errors
    /// [`AvroError`] on the first defect, and whatever `each` refuses.
    pub fn for_each<E: From<AvroError>>(
        &self,
        mut each: impl FnMut(Value<'_>) -> std::result::Result<(), E>,
    ) -> std::result::Result<(), E> {
        let mut file = Cursor { rest: self.body };
        let mut d = Decoder {
            schema: &self.schema,
            values: 0,
            record_values: 0,
        };
        let mut decoded = 0usize;
        while !file.rest.is_empty() {
            let count = file.length()?;
            let raw = file.bytes()?;
            if file.take(16)? != self.sync {
                return Err(AvroError::Malformed("a block without the sync marker").into());
            }
            let plain;
            let data = if self.deflate {
                plain = inflate(raw)?;
                plain.as_slice()
            } else {
                raw
            };
            decoded = decoded.saturating_add(data.len());
            if data.len() > MAX_BLOCK || decoded > MAX_DECODED {
                return Err(AvroError::TooLarge("bytes").into());
            }
            let mut c = Cursor { rest: data };
            for _ in 0..count {
                d.record_values = 0;
                each(d.decode(self.schema.root, &mut c, 0)?)?;
            }
            if !c.rest.is_empty() {
                return Err(AvroError::Malformed("bytes after a block's last value").into());
            }
        }
        Ok(())
    }
}

/// A raw deflate stream, at most [`MAX_BLOCK`] bytes out.
fn inflate(raw: &[u8]) -> Result<Vec<u8>> {
    use std::io::Read as _;

    let mut out = Vec::new();
    let limit = u64::try_from(MAX_BLOCK).unwrap_or(u64::MAX);
    flate2::read::DeflateDecoder::new(raw)
        .take(limit.saturating_add(1))
        .read_to_end(&mut out)
        .map_err(|_| AvroError::Malformed("a block that does not inflate"))?;
    Ok(out)
}
