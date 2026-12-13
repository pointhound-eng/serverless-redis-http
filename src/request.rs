// Borrow each argument until its row and the request-wide budget have been
// checked. A 1 MiB input can otherwise create hundreds of thousands of Values.
use axum::http::StatusCode as Code;
use serde::{
    Deserialize, Deserializer,
    de::{Error, SeqAccess, Visitor},
};
use serde_json::value::RawValue;
use std::fmt;

struct Items<'a, const MAX: usize>(Vec<&'a RawValue>);

impl<'de, const MAX: usize> Deserialize<'de> for Items<'de, MAX> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct List<const N: usize>;
        impl<'de, const N: usize> Visitor<'de> for List<N> {
            type Value = Items<'de, N>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a nonempty command or batch")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    if items.len() == N {
                        return Err(A::Error::custom("too many items"));
                    }
                    items.push(item);
                }
                if items.is_empty() {
                    return Err(A::Error::custom("empty array"));
                }
                Ok(Items(items))
            }
        }
        d.deserialize_seq(List::<MAX>)
    }
}

fn argument(raw: &RawValue) -> Result<String, Code> {
    let text = raw.get();
    match text.as_bytes()[0] {
        b'"' => serde_json::from_str(text).map_err(|_| Code::BAD_REQUEST),
        // RawValue has already validated the JSON grammar. Keep exact integers.
        b't' | b'f' | b'-' | b'0'..=b'9' => Ok(text.to_owned()),
        _ => Err(Code::BAD_REQUEST),
    }
}

pub fn parse(body: axum::body::Bytes, batch: bool, admin: bool) -> Result<Vec<Vec<String>>, Code> {
    let rows = if batch {
        serde_json::from_slice::<Items<4096>>(&body)
            .map_err(|_| Code::BAD_REQUEST)?
            .0
    } else {
        vec![serde_json::from_slice::<&RawValue>(&body).map_err(|_| Code::BAD_REQUEST)?]
    };
    let mut remaining = 65536usize;
    rows.into_iter()
        .map(|row| {
            let row = serde_json::from_str::<Items<32776>>(row.get())
                .map_err(|_| Code::BAD_REQUEST)?
                .0;
            remaining = remaining.checked_sub(row.len()).ok_or(Code::BAD_REQUEST)?;
            if row.len() > 16384 {
                let name = argument(row[0])?;
                if !name.eq_ignore_ascii_case("VECTOR.ADD")
                    && !name.eq_ignore_ascii_case("VECTOR.QUERY")
                {
                    return Err(Code::BAD_REQUEST);
                }
            }
            let args = row
                .into_iter()
                .map(argument)
                .collect::<Result<Vec<_>, _>>()?;
            if !crate::allowed(&args, admin) {
                return Err(Code::FORBIDDEN);
            }
            Ok(args)
        })
        .collect()
}
