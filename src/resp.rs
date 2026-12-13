use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::io::{self, Write};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt};

pub const MAX_REPLY: usize = 8 << 20;

#[derive(Debug)]
pub enum Reply {
    Data(Vec<u8>),
    Integer(i64),
    Null,
    Error(String),
    Array(Vec<Reply>),
}

impl Reply {
    fn value(self, encoded: bool) -> Value {
        match self {
            Self::Data(s) if encoded => Value::String(STANDARD.encode(s)),
            Self::Data(s) => Value::String(String::from_utf8_lossy(&s).into_owned()),
            Self::Null => Value::Null,
            Self::Integer(n) => n.into(),
            Self::Array(items) => {
                Value::Array(items.into_iter().map(|v| v.value(encoded)).collect())
            }
            Self::Error(message) => json!({"error": message}),
        }
    }

    pub fn envelope(self, encoded: bool) -> Value {
        match self {
            Self::Error(message) => json!({"error": message}),
            Self::Data(ref s) if s == b"OK" => json!({"result":"OK"}),
            reply => json!({"result": reply.value(encoded)}),
        }
    }
}

pub fn pack(out: &mut Vec<u8>, args: &[impl AsRef<str>]) {
    write!(out, "*{}\r\n", args.len()).unwrap();
    for arg in args {
        let s = arg.as_ref();
        write!(out, "${}\r\n{}\r\n", s.len(), s).unwrap();
    }
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

pub async fn read(
    reader: &mut (impl AsyncBufRead + Unpin),
    budget: &mut usize,
    depth: u8,
) -> io::Result<Reply> {
    if depth > 64 {
        return Err(invalid());
    }
    // Charge for decoded nodes too, including empty arrays and nil elements.
    *budget = budget.checked_sub(64).ok_or_else(invalid)?;
    let mut line = Vec::new();
    reader.take(65536).read_until(b'\n', &mut line).await?;
    *budget = budget.checked_sub(line.len()).ok_or_else(invalid)?;
    let (&kind, bytes) = line
        .strip_suffix(b"\r\n")
        .and_then(|s| s.split_first())
        .ok_or_else(invalid)?;
    match kind {
        b'+' => Ok(Reply::Data(bytes.to_vec())),
        b'-' if bytes == b"NOSCRIPT No matching script." => Ok(Reply::Error(
            "NOSCRIPT No matching script. Please use EVAL.".into(),
        )),
        b'-' => Ok(Reply::Error(String::from_utf8_lossy(bytes).into_owned())),
        b':' => Ok(Reply::Integer(
            std::str::from_utf8(bytes)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(invalid)?,
        )),
        b'$' | b'*' if bytes == b"-1" => Ok(Reply::Null),
        b'$' | b'*' => {
            let n: usize = std::str::from_utf8(bytes)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(invalid)?;
            if kind == b'$' {
                *budget = budget.checked_sub(n).ok_or_else(invalid)?;
                let mut data = vec![0; n];
                reader.read_exact(&mut data).await?;
                if reader.read_u16().await? != 0x0d0a {
                    return Err(invalid());
                }
                Ok(Reply::Data(data))
            } else {
                if n > *budget / 64 {
                    return Err(invalid());
                }
                let mut items = Vec::with_capacity(n);
                for _ in 0..n {
                    items.push(Box::pin(read(reader, budget, depth + 1)).await?);
                }
                Ok(Reply::Array(items))
            }
        }
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bounds_and_framing() {
        for bad in [
            "$999999999\r\n",
            "*999999999\r\n",
            "$1\r\naXX",
            "+bad\n",
            "*1\r\n",
            &"*1\r\n".repeat(70),
        ] {
            assert!(read(&mut bad.as_bytes(), &mut 10000, 0).await.is_err());
        }
        let mut input = b"*3\r\n$1\r\n\xff\r\n$-1\r\n:4\r\n".as_slice();
        assert_eq!(
            read(&mut input, &mut 1000, 0).await.unwrap().envelope(true),
            json!({"result":["/w==",null,4]})
        );
    }
}
