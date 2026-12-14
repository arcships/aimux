//! RFC 8259 JSON parser and exact decimal comparator for transport replay
//! Exact matching (RFC-0048 §5.2). Compares numbers by exact normalized
//! decimal representation without `f64` rounding or `serde_json/arbitrary_precision`.

use std::collections::BTreeMap;

const MAX_JSON_DEPTH: usize = 128;

#[derive(Debug, PartialEq, Eq)]
struct CanonicalDecimal {
    neg: bool,
    digits: String,
    exp10: i128,
}

#[derive(Debug, PartialEq, Eq)]
enum CanonicalJson {
    Null,
    Bool(bool),
    Number(CanonicalDecimal),
    String(String),
    Array(Vec<CanonicalJson>),
    Object(BTreeMap<String, CanonicalJson>),
}

/// Returns `Ok(true)` when two UTF-8 RFC 8259 JSON payloads are canonically
/// equal (object key order ignored, array order preserved, `null` distinct
/// from absent keys, numbers compared as exact decimal values).
pub(crate) fn json_bytes_equal(a: &[u8], b: &[u8]) -> Result<bool, &'static str> {
    let left = parse_json(a)?;
    let right = parse_json(b)?;
    Ok(left == right)
}

fn parse_json(input: &[u8]) -> Result<CanonicalJson, &'static str> {
    let text = std::str::from_utf8(input).map_err(|_| "invalid UTF-8 JSON")?;
    let mut parser = Parser {
        bytes: text.as_bytes(),
        pos: 0,
    };
    parser.skip_ws();
    let value = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err("trailing tokens after JSON value");
    }
    Ok(value)
}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_bytes(&mut self, literal: &[u8]) -> Result<(), &'static str> {
        if self.bytes.get(self.pos..self.pos + literal.len()) == Some(literal) {
            self.pos += literal.len();
            Ok(())
        } else {
            Err("unexpected JSON literal")
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<CanonicalJson, &'static str> {
        if depth > MAX_JSON_DEPTH {
            return Err("JSON nesting depth exceeded");
        }
        let b = self.peek().ok_or("unexpected end of JSON input")?;
        match b {
            b'n' => {
                self.expect_bytes(b"null")?;
                Ok(CanonicalJson::Null)
            }
            b't' => {
                self.expect_bytes(b"true")?;
                Ok(CanonicalJson::Bool(true))
            }
            b'f' => {
                self.expect_bytes(b"false")?;
                Ok(CanonicalJson::Bool(false))
            }
            b'"' => self.parse_string().map(CanonicalJson::String),
            b'[' => self.parse_array(depth + 1),
            b'{' => self.parse_object(depth + 1),
            b'-' | b'0'..=b'9' => self.parse_number().map(CanonicalJson::Number),
            _ => Err("unexpected JSON token"),
        }
    }

    fn parse_array(&mut self, depth: usize) -> Result<CanonicalJson, &'static str> {
        self.pos += 1; // '['
        self.skip_ws();
        let mut items = Vec::new();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(CanonicalJson::Array(items));
        }
        loop {
            items.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(CanonicalJson::Array(items));
                }
                _ => return Err("expected ',' or ']' in JSON array"),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<CanonicalJson, &'static str> {
        self.pos += 1; // '{'
        self.skip_ws();
        let mut map = BTreeMap::new();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(CanonicalJson::Object(map));
        }
        loop {
            if self.peek() != Some(b'"') {
                return Err("expected JSON object key string");
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err("expected ':' after JSON object key");
            }
            self.pos += 1;
            self.skip_ws();
            let val = self.parse_value(depth)?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws();
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(CanonicalJson::Object(map));
                }
                _ => return Err("expected ',' or '}' in JSON object"),
            }
        }
    }

    fn parse_string(&mut self) -> Result<String, &'static str> {
        self.pos += 1; // opening '"'
        let mut out = String::new();
        let mut chunk_start = self.pos;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                out.push_str(
                    std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                        .map_err(|_| "invalid UTF-8 string")?,
                );
                self.pos += 1;
                return Ok(out);
            }
            if b < 0x20 {
                return Err("unescaped control character in JSON string");
            }
            if b == b'\\' {
                out.push_str(
                    std::str::from_utf8(&self.bytes[chunk_start..self.pos])
                        .map_err(|_| "invalid UTF-8 string")?,
                );
                self.pos += 1;
                let esc = self.peek().ok_or("unterminated JSON string escape")?;
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            self.expect_bytes(b"\\u")
                                .map_err(|_| "missing low surrogate in JSON string")?;
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return Err("invalid low surrogate in JSON string");
                            }
                            let combined = 0x10000
                                + (((u32::from(code) - 0xD800) << 10) | (u32::from(low) - 0xDC00));
                            let ch = char::from_u32(combined)
                                .ok_or("invalid Unicode scalar from surrogate pair")?;
                            out.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return Err("unpaired low surrogate in JSON string");
                        } else {
                            let ch = char::from_u32(u32::from(code))
                                .ok_or("invalid Unicode scalar in JSON string")?;
                            out.push(ch);
                        }
                    }
                    _ => return Err("invalid escape sequence in JSON string"),
                }
                chunk_start = self.pos;
            } else {
                self.pos += 1;
            }
        }
        Err("unterminated JSON string")
    }

    fn parse_hex4(&mut self) -> Result<u16, &'static str> {
        let slice = self
            .bytes
            .get(self.pos..self.pos + 4)
            .ok_or("truncated \\uXXXX escape")?;
        let text = std::str::from_utf8(slice).map_err(|_| "invalid hex escape")?;
        let val = u16::from_str_radix(text, 16).map_err(|_| "invalid hex digit in \\uXXXX")?;
        self.pos += 4;
        Ok(val)
    }

    fn parse_number(&mut self) -> Result<CanonicalDecimal, &'static str> {
        let neg = if self.peek() == Some(b'-') {
            self.pos += 1;
            true
        } else {
            false
        };

        let int_start = self.pos;
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err("leading zero in JSON number");
                }
            }
            Some(b'1'..=b'9') => {
                self.pos += 1;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err("invalid JSON number"),
        }
        let int_digits = &self.bytes[int_start..self.pos];

        let frac_digits = if self.peek() == Some(b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err("missing fractional digits in JSON number");
            }
            &self.bytes[frac_start..self.pos]
        } else {
            &[][..]
        };

        let exp_slice = if matches!(self.peek(), Some(b'e' | b'E')) {
            self.pos += 1;
            let exp_start = self.pos;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let digits_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == digits_start {
                return Err("missing exponent digits in JSON number");
            }
            Some(&self.bytes[exp_start..self.pos])
        } else {
            None
        };

        let mut digits = String::with_capacity(int_digits.len() + frac_digits.len());
        for &d in int_digits.iter().chain(frac_digits.iter()) {
            digits.push(d as char);
        }
        let trimmed_leading = digits.trim_start_matches('0');
        if trimmed_leading.is_empty() {
            return Ok(CanonicalDecimal {
                neg: false,
                digits: String::new(),
                exp10: 0,
            });
        }
        let trimmed_both = trimmed_leading.trim_end_matches('0');
        let trailing_zeros = trimmed_leading.len() - trimmed_both.len();

        let raw_exp: i128 = match exp_slice {
            Some(slice) => {
                let s = std::str::from_utf8(slice).map_err(|_| "invalid exponent")?;
                s.parse::<i128>().map_err(|_| "JSON exponent overflow")?
            }
            None => 0,
        };
        let frac_len = i128::try_from(frac_digits.len()).map_err(|_| "fraction length overflow")?;
        let trailing = i128::try_from(trailing_zeros).map_err(|_| "trailing zero overflow")?;
        let exp10 = raw_exp
            .checked_sub(frac_len)
            .and_then(|v| v.checked_add(trailing))
            .ok_or("JSON exponent arithmetic overflow")?;

        Ok(CanonicalDecimal {
            neg,
            digits: trimmed_both.to_owned(),
            exp10,
        })
    }
}
