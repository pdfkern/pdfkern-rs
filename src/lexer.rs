use crate::error::Error;
use crate::object::{Dict, Value};

/// How deep arrays and dictionaries of a file may nest.
pub(crate) const MAX_DEPTH: usize = 100;

/// Reads the values of a PDF file.
pub(crate) struct Lexer<'a> {
    pub data: &'a [u8],
    pub pos: usize,
    /// The last position before it went back.
    pub far: usize,
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\n' | b'\r' | b'\t' | 0x0C | 0)
}

pub(crate) fn is_delimiter(c: u8) -> bool {
    b"()<>[]{}/%".contains(&c)
}

/// A whole number, with or without a sign.
pub(crate) fn integer(word: &[u8]) -> Option<i64> {
    std::str::from_utf8(word).ok()?.parse().ok()
}

impl<'a> Lexer<'a> {
    pub fn new(data: &'a [u8], pos: usize) -> Self {
        Self { data, pos, far: 0 }
    }

    /// How much was read from a position on.
    pub fn read(&self, from: usize) -> usize {
        self.pos.max(self.far) - from
    }

    fn peek(&self) -> Option<u8> {
        self.data.get(self.pos).copied()
    }

    pub fn rest(&self) -> &'a [u8] {
        self.data.get(self.pos..).unwrap_or_default()
    }

    pub fn skip_space(&mut self) {
        while let Some(c) = self.peek() {
            if c == b'%' {
                while self.peek().is_some_and(|c| c != b'\n' && c != b'\r') {
                    self.pos += 1;
                }
            } else if is_space(c) {
                self.pos += 1;
            } else {
                return;
            }
        }
    }

    /// Skips the text `s` when it is next.
    pub fn has(&mut self, s: &str) -> bool {
        let found = self.rest().starts_with(s.as_bytes());
        if found {
            self.pos += s.len();
        }
        found
    }

    /// Reads up to the next space or delimiter.
    pub fn word(&mut self) -> &'a [u8] {
        let rest = self.rest();
        let end = rest
            .iter()
            .position(|&c| is_space(c) || is_delimiter(c))
            .unwrap_or(rest.len());
        self.pos += end;
        rest.get(..end).unwrap_or_default()
    }

    fn wrong(&self, place: &str) -> Error {
        Error::damaged(format!("syntax error{place} at byte {}", self.pos))
    }

    /// Reads a value, a reference or a keyword.
    pub fn value(&mut self, depth: usize) -> Result<Value, Error> {
        if depth > MAX_DEPTH {
            return Err(Error::damaged("values nest too deep"));
        }
        self.skip_space();
        if self.pos >= self.data.len() {
            return Err(Error::damaged("syntax error: the file ends"));
        }
        if self.has("<<") {
            return self.dict(depth);
        } else if self.has("<") {
            return self.hex_string();
        } else if self.has("(") {
            return self.literal_string();
        } else if self.has("/") {
            return Ok(Value::Name(self.name()));
        } else if self.has("[") {
            let mut list = Vec::new();
            loop {
                self.skip_space();
                if self.has("]") {
                    return Ok(Value::Array(list));
                }
                match self.value(depth + 1)? {
                    Value::Keyword(_) => return Err(self.wrong(" in an array")),
                    v => list.push(v),
                }
            }
        }
        let word = self.word();
        match word {
            b"" => return Err(self.wrong("")),
            b"true" => return Ok(Value::Bool(true)),
            b"false" => return Ok(Value::Bool(false)),
            b"null" => return Ok(Value::Null),
            _ => {}
        }
        let number = |c: &u8| matches!(c, b'+' | b'-' | b'.' | b'0'..=b'9' | b'e' | b'E');
        if !word.iter().all(number) || word.starts_with(b"e") || word.starts_with(b"E") {
            return Ok(Value::Keyword(word.to_vec()));
        }
        let Some(n) = integer(word) else {
            return Ok(real(word).map_or_else(|| Value::Keyword(word.to_vec()), Value::Exact));
        };
        if n >= 0 && !word.starts_with(b"+") {
            // perhaps "12 0 R"
            let back = self.pos;
            self.skip_space();
            let generation = self.word();
            if !generation.starts_with(b"+")
                && integer(generation).is_some_and(|g| u32::try_from(g).is_ok())
            {
                self.skip_space();
                if self.word() == b"R" {
                    return Ok(Value::SrcRef(n));
                }
            }
            self.far = self.far.max(self.pos);
            self.pos = back;
        }
        Ok(Value::Int(n))
    }

    fn dict(&mut self, depth: usize) -> Result<Value, Error> {
        let mut d = Dict::new();
        loop {
            self.skip_space();
            if self.has(">>") {
                return Ok(Value::Dict(d));
            }
            if !self.has("/") {
                return Err(self.wrong(" in a dictionary"));
            }
            let key = self.name();
            match self.value(depth + 1)? {
                Value::Keyword(_) => return Err(self.wrong(" in a dictionary")),
                v => d.insert(key, v),
            };
        }
    }

    fn name(&mut self) -> Vec<u8> {
        let mut rest = self.word();
        let mut out = Vec::with_capacity(rest.len());
        while let [c, tail @ ..] = rest {
            rest = tail;
            if let (b'#', [a, b, tail @ ..]) = (c, tail)
                && let (Some(a), Some(b)) = (hex_digit(*a), hex_digit(*b))
            {
                out.push(a << 4 | b);
                rest = tail;
            } else {
                out.push(*c);
            }
        }
        out
    }

    fn hex_string(&mut self) -> Result<Value, Error> {
        let rest = self.rest();
        let end = rest
            .iter()
            .position(|&c| c == b'>')
            .ok_or_else(|| self.wrong(": a string does not end"))?;
        self.pos += end + 1;
        unhex(rest.get(..end).unwrap_or_default()).map(Value::Str)
    }

    fn literal_string(&mut self) -> Result<Value, Error> {
        let mut out = Vec::new();
        let mut open = 1;
        while let Some(mut c) = self.peek() {
            self.pos += 1;
            match c {
                b'(' => open += 1,
                b')' => {
                    open -= 1;
                    if open == 0 {
                        return Ok(Value::Str(out));
                    }
                }
                b'\\' => {
                    let Some(escaped) = self.peek() else { continue };
                    self.pos += 1;
                    c = match escaped {
                        b'n' => b'\n',
                        b'r' => b'\r',
                        b't' => b'\t',
                        b'b' => 8,
                        b'f' => 0x0C,
                        b'0'..=b'7' => {
                            let mut code = escaped - b'0';
                            for _ in 0..2 {
                                if let Some(digit @ b'0'..=b'7') = self.peek() {
                                    code = code << 3 | (digit - b'0');
                                    self.pos += 1;
                                }
                            }
                            code
                        }
                        b'\n' => continue, // the string goes on in the next line
                        b'\r' => {
                            self.has("\n");
                            continue;
                        }
                        other => other,
                    };
                }
                _ => {} // also \r, which should become \n: many programs write bytes this way, and viewers show them
            }
            out.push(c);
        }
        Err(self.wrong(": a string does not end"))
    }
}

/// A number with decimals. A word that only starts like one is none, and neither is a number without an end.
fn real(word: &[u8]) -> Option<f64> {
    let text = std::str::from_utf8(word).ok()?;
    text.parse().ok().filter(|v: &f64| v.is_finite())
}

fn hex_digit(c: u8) -> Option<u8> {
    char::from(c)
        .to_digit(16)
        .and_then(|v| u8::try_from(v).ok())
}

/// Reads hexadecimal digits with spaces between them. A missing last digit is 0.
pub(crate) fn unhex(digits: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(digits.len() / 2 + 1);
    let mut high = None;
    for &c in digits.iter().filter(|c| !is_space(**c)) {
        let v = hex_digit(c).ok_or_else(|| {
            Error::damaged(format!(
                "syntax error: {:?} is no hexadecimal digit",
                char::from(c)
            ))
        })?;
        high = match high {
            None => Some(v << 4),
            Some(high) => {
                out.push(high | v);
                None
            }
        };
    }
    out.extend(high);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{Lexer, Value};

    #[test]
    fn values_of_a_source() {
        let text = |s: &[u8]| Value::Str(s.to_vec());
        let word = |s: &[u8]| Value::Keyword(s.to_vec());
        for (data, want) in [
            (
                r"(\061\101\377\060\7\18\1234\400\777)",
                text(b"1A\xFF0\x07\x018S4\x00\xFF"),
            ),
            ("(a\r\nb\rc\nd\\\r\ne\\re)", text(b"a\r\nb\rc\nde\re")),
            ("+inf", word(b"+inf")),
            ("-nan", word(b"-nan")),
            ("1_0", word(b"1_0")),
            ("0x1p2", word(b"0x1p2")),
            ("-.5", Value::Exact(-0.5)),
        ] {
            let bytes = data.as_bytes();
            let got = Lexer::new(bytes, 0).value(0);
            assert!(got.as_ref().is_ok_and(|v| *v == want), "{data}");
        }
    }
}
