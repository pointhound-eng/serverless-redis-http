//! Valkey JSON visits parents first. For simple recursive field reads, fetch
//! the document once and emit children before parents in SDK result order.
use crate::resp::Reply;
use serde_json::Value;
use std::io::{self, Write};

const MAX_INPUT: usize = 256 << 10;
const MAX_OUTPUT: usize = 512 << 10;
const MAX_VISITS: usize = 65_536;

fn recursive(path: &str) -> bool {
    path.strip_prefix("$..").is_some_and(|field| {
        (1..=128).contains(&field.len())
            && field
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    })
}

pub fn translate(args: &[String]) -> Option<Vec<String>> {
    let name = args.first()?.to_ascii_uppercase();
    match name.as_str() {
        "JSON.RESP" if (2..=3).contains(&args.len()) => Some(args.to_vec()),
        "JSON.CLEAR" if (2..=3).contains(&args.len()) => Some(vec![
            "EVAL".into(),
            include_str!("json_clear.lua").into(),
            "1".into(),
            args[1].clone(),
            args.get(2).cloned().unwrap_or_else(|| ".".into()),
        ]),
        _ if args.len() < 3 => None,
        "JSON.MGET" if recursive(args.last()?) => {
            let mut command = args.to_vec();
            *command.last_mut()? = ".".into();
            Some(command)
        }
        "JSON.GET" if args.len() <= 18 && args[2..].iter().all(|s| recursive(s)) => {
            Some(vec!["JSON.GET".into(), args[1].clone()])
        }
        "JSON.OBJLEN" | "JSON.OBJKEYS" if args.len() == 3 && recursive(&args[2]) => {
            Some(vec!["JSON.GET".into(), args[1].clone()])
        }
        _ => None,
    }
}

struct Budget {
    input: usize,
    visits: usize,
    output: usize,
}

fn spend(remaining: &mut usize, amount: usize) -> io::Result<()> {
    *remaining = remaining
        .checked_sub(amount)
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok(())
}

fn visit(
    value: &Value,
    field: &str,
    visits: &mut usize,
    emit: &mut impl FnMut(&Value) -> io::Result<()>,
) -> io::Result<()> {
    spend(visits, 1)?;
    match value {
        Value::Object(map) => {
            for child in map.values() {
                visit(child, field, visits, emit)?;
            }
            if let Some(found) = map.get(field) {
                emit(found)?;
            }
        }
        Value::Array(items) => {
            for child in items {
                visit(child, field, visits, emit)?;
            }
        }
        _ => (),
    }
    Ok(())
}

// A nested matching value can be returned repeatedly through its ancestors.
// Charge serialized bytes as written instead of cloning the matching trees.
struct Output<'a> {
    bytes: Vec<u8>,
    remaining: &'a mut usize,
}

impl Write for Output<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        spend(self.remaining, buf.len())?;
        self.bytes.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Budget {
    fn document(&mut self, paths: &[String], name: &str, reply: Reply) -> io::Result<Reply> {
        let Reply::Data(bytes) = reply else {
            return Ok(reply);
        };
        spend(&mut self.input, bytes.len())?;
        let root: Value = serde_json::from_slice(&bytes)?;
        if matches!(name, "JSON.OBJLEN" | "JSON.OBJKEYS") {
            let mut result = Vec::new();
            visit(&root, &paths[0][3..], &mut self.visits, &mut |v| {
                spend(&mut self.output, 64)?;
                result.push(match v {
                    Value::Object(map) if name == "JSON.OBJKEYS" => {
                        let mut keys = Vec::new();
                        for field in map.keys() {
                            spend(&mut self.output, 64 + field.len())?;
                            keys.push(Reply::Data(field.as_bytes().to_vec()));
                        }
                        Reply::Array(keys)
                    }
                    Value::Object(map) => Reply::Integer(map.len() as i64),
                    _ => Reply::Null,
                });
                Ok(())
            })?;
            return Ok(Reply::Array(result));
        }
        let mut out = Output {
            bytes: vec![],
            remaining: &mut self.output,
        };
        if paths.len() > 1 {
            out.write_all(b"{")?;
        }
        for (i, path) in paths.iter().enumerate() {
            if i > 0 {
                out.write_all(b",")?;
            }
            if paths.len() > 1 {
                serde_json::to_writer(&mut out, path)?;
                out.write_all(b":")?;
            }
            out.write_all(b"[")?;
            let mut first = true;
            visit(&root, &path[3..], &mut self.visits, &mut |v| {
                if !first {
                    out.write_all(b",")?;
                }
                first = false;
                serde_json::to_writer(&mut out, v)?;
                Ok(())
            })?;
            out.write_all(b"]")?;
        }
        if paths.len() > 1 {
            out.write_all(b"}")?;
        }
        Ok(Reply::Data(out.bytes))
    }
}

// Valkey JSON returns each object member as a pair. The SDK expects an
// alternating key/value list after the opening marker, including nested objects.
fn flatten_resp(reply: Reply) -> Reply {
    let Reply::Array(items) = reply else {
        return reply;
    };
    let object = matches!(items.first(), Some(Reply::Data(marker)) if marker == b"{");
    let mut result = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Reply::Array(pair) if object && pair.len() == 2 => {
                result.extend(pair.into_iter().map(flatten_resp));
            }
            other => result.push(flatten_resp(other)),
        }
    }
    Reply::Array(result)
}

/// Only called for commands accepted by translate().
pub fn convert(original: &[String], reply: Reply) -> Reply {
    let name = original[0].to_ascii_uppercase();
    if name == "JSON.CLEAR" {
        return reply;
    }
    if name == "JSON.RESP" {
        if original.get(2).is_some_and(|path| path.starts_with('$'))
            && let Reply::Array(items) = reply
        {
            return Reply::Array(items.into_iter().map(flatten_resp).collect());
        }
        return flatten_resp(reply);
    }
    let mut budget = Budget {
        input: MAX_INPUT,
        visits: MAX_VISITS,
        output: MAX_OUTPUT,
    };
    let result = if name == "JSON.MGET" {
        let Reply::Array(rows) = reply else {
            return reply;
        };
        let paths = &original[original.len() - 1..];
        rows.into_iter()
            .map(|row| budget.document(paths, &name, row))
            .collect::<io::Result<Vec<_>>>()
            .map(Reply::Array)
    } else {
        budget.document(&original[2..], &name, reply)
    };
    result.unwrap_or_else(|_| {
        Reply::Error("ERR invalid or over-limit recursive JSON response".into())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    #[test]
    fn leaves_other_paths_and_commands_native() {
        for cmd in [
            "json.get k $.x",
            "json.get k $..x $.y",
            "json.get k $..a[1]",
            "json.get k $..*",
            "json.del k $..x",
            "json.mget $..field",
        ] {
            assert!(translate(&args(cmd)).is_none());
        }
        assert_eq!(
            translate(&args("json.mget a b $..x")),
            Some(args("json.mget a b ."))
        );
        assert_eq!(
            translate(&args("json.objlen k $..x")),
            Some(args("JSON.GET k"))
        );
    }

    #[test]
    fn emits_postorder_without_reversing_siblings() {
        let doc = br#"{"a":1,"z":{"a":2},"b":[{"a":3},{"a":null}]}"#;
        let reply = convert(&args("JSON.GET k $..a $..x"), Reply::Data(doc.to_vec()));
        let Reply::Data(bytes) = reply else {
            panic!("expected JSON data")
        };
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"$..a":[2,3,null,1], "$..x":[]})
        );
    }

    #[test]
    fn recursive_object_keys_distinguish_empty_objects_from_non_objects() {
        let doc = br#"{"field":[],"nested":[{"field":{"x":1,"y":2}},{"field":{}}]}"#;
        let query = args("JSON.OBJKEYS k $..field");
        assert_eq!(translate(&query), Some(args("JSON.GET k")));
        let reply = convert(&query, Reply::Data(doc.to_vec()));
        assert_eq!(reply.envelope(false), json!({"result":[["x","y"],[],null]}));
    }

    #[test]
    fn resp_flattens_object_members_and_preserves_arrays() {
        use Reply::{Array, Data, Integer};
        let text = |s: &str| Data(s.as_bytes().to_vec());
        let object = Array(vec![
            text("{"),
            Array(vec![text("x"), Array(vec![text("["), Integer(42)])]),
            Array(vec![
                text("y"),
                Array(vec![text("{"), Array(vec![text("k"), Integer(1)])]),
            ]),
        ]);
        let reply = convert(&args("JSON.RESP k $.*"), Array(vec![text("{"), object]));
        assert_eq!(
            reply.envelope(false),
            json!({"result":["{",["{","x",["[",42],"y",["{","k",1]]]})
        );
    }

    #[test]
    fn limits_repeated_matches_and_total_multi_get_input() {
        let nested = format!(
            "{}\"{}\"{}",
            "{\"x\":".repeat(8),
            "a".repeat(100_000),
            "}".repeat(8)
        );
        let expanded = convert(&args("JSON.GET k $..x"), Reply::Data(nested.into_bytes()));
        assert!(matches!(expanded, Reply::Error(_)));
        let docs = (0..2)
            .map(|_| Reply::Data(format!("\"{}\"", "b".repeat(MAX_INPUT / 2)).into_bytes()))
            .collect();
        let multi = convert(&args("JSON.MGET a b $..x"), Reply::Array(docs));
        assert!(matches!(multi, Reply::Error(_)));
    }
}
