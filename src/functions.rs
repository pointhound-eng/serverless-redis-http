use crate::{backend::Backend, resp::Reply};

fn field<'a>(row: &'a Reply, name: &[u8]) -> Option<&'a Reply> {
    let Reply::Array(items) = row else {
        return None;
    };
    let (pairs, remainder) = items.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    pairs.iter().find_map(|[key, value]| match key {
        Reply::Data(key) if key == name => Some(value),
        _ => None,
    })
}

// Only unflagged Lua functions need adaptation. Other flags can carry restrictions
// (such as no-cluster) that must remain under native FCALL_RO enforcement.
fn source<'a>(reply: &'a Reply, name: &str) -> Option<&'a str> {
    let Reply::Array(libraries) = reply else {
        return None;
    };
    if libraries.len() > 128 {
        return None;
    }
    for library in libraries {
        let Some(Reply::Array(functions)) = field(library, b"functions") else {
            continue;
        };
        if !functions.iter().any(|f| {
            matches!(field(f, b"name"), Some(Reply::Data(id)) if id == name.as_bytes())
                && matches!(field(f, b"flags"), Some(Reply::Array(flags)) if flags.is_empty())
        }) {
            continue;
        }
        let Reply::Data(code) = field(library, b"library_code")? else {
            return None;
        };
        if code.len() > 64 * 1024
            || !matches!(field(library, b"engine"), Some(Reply::Data(engine)) if engine == b"LUA")
        {
            return None;
        }
        let (header, body) = std::str::from_utf8(code).ok()?.split_once('\n')?;
        return header.starts_with("#!lua ").then_some(body);
    }
    None
}

/// Admin-only. Valkey otherwise rejects unflagged functions before executing even a pure read.
pub async fn prepare(db: &Backend, mut args: Vec<String>) -> Result<Vec<String>, &'static str> {
    const BAD: &str = "invalid FCALL_RO arguments";
    if args.len() < 3 || !args[0].eq_ignore_ascii_case("FCALL_RO") {
        return Err(BAD);
    }
    let numkeys = args[2].parse::<usize>().map_err(|_| BAD)?;
    if numkeys > args.len() - 3 {
        return Err(BAD);
    }

    // An unsupported/denied lookup keeps the native read-only command intact.
    let list = vec!["FUNCTION".into(), "LIST".into(), "WITHCODE".into()];
    let Ok(replies) = db.execute(&[list], false).await else {
        return Ok(args);
    };
    if let Some(body) = replies.first().and_then(|r| source(r, &args[1])) {
        let script = include_str!("functions.lua").replace("-- LIBRARY_BODY", body);
        args[0] = "EVAL_RO".into();
        let target = std::mem::replace(&mut args[1], script);
        args.insert(3 + numkeys, target);
    }
    Ok(args)
}
