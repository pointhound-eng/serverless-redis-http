use crate::{backend::Backend, resp::Reply, search};
use std::time::Duration;

const CATALOG: &str = "__srh:search:sources";
const SOURCE: &str = include_str!("source.lua");

fn source_cmd(args: &[String]) -> Vec<String> {
    let op = &args[0];
    let verb = if matches!(op.as_str(), "SEARCH.CREATE" | "SEARCH.DROP") {
        "EVAL"
    } else {
        "EVAL_RO"
    };
    vec![
        verb.into(),
        SOURCE.into(),
        "1".into(),
        CATALOG.into(),
        op.clone(),
        args[1].clone(),
        serde_json::to_string(args).unwrap(),
    ]
}

pub fn listing(args: &[String]) -> bool {
    args.len() >= 4
        && args[0].eq_ignore_ascii_case("SCAN")
        && args[2..]
            .as_chunks::<2>()
            .0
            .iter()
            .any(|[opt, v]| opt.eq_ignore_ascii_case("TYPE") && v.eq_ignore_ascii_case("search"))
}

const ALIASES: &str = "__srh:search:aliases";

async fn lookup(db: &Backend, cmd: Vec<String>) -> Result<Reply, &'static str> {
    db.execute(&[cmd], false)
        .await
        .map_err(|_| "index lookup failed")?
        .pop()
        .ok_or("empty lookup response")
}

pub async fn prepare(db: &Backend, mut args: Vec<String>) -> Result<Vec<String>, &'static str> {
    if args.len() > 1024 || args.iter().map(String::len).sum::<usize>() > 32768 {
        return Err("search argument limit");
    }
    if listing(&args) {
        args[0] = "SCAN".into();
        return Ok(source_cmd(&args));
    }
    let invalid = "invalid search alias or index";
    args[0].make_ascii_uppercase();
    if args
        .iter()
        .skip(1)
        .take(1)
        .any(|s| s.is_empty() || s.len() > 128)
    {
        return Err(invalid);
    }
    match args[0].as_str() {
        "SEARCH.ALIASADD" if args.len() == 3 => {
            if args[2].is_empty() || args[2].len() > 128 || args[1] == args[2] {
                return Err(invalid);
            }
            return Ok(vec![
                "HSET".into(),
                ALIASES.into(),
                args[1].clone(),
                args[2].clone(),
            ]);
        }
        "SEARCH.ALIASDEL" if args.len() == 2 => {
            return Ok(vec!["HDEL".into(), ALIASES.into(), args[1].clone()]);
        }
        "SEARCH.LISTALIASES" if args.len() == 1 => {
            return Ok(vec!["HGETALL".into(), ALIASES.into()]);
        }
        "SEARCH.CREATE"
            if args
                .windows(2)
                .find(|w| w[0] == "ON")
                .is_some_and(|w| matches!(w[1].as_str(), "STRING" | "STREAM")) =>
        {
            if matches!(
                lookup(db, vec!["FT.INFO".into(), args[1].clone()]).await?,
                Reply::Array(_)
            ) {
                return Err("index already exists");
            }
            return Ok(source_cmd(&args));
        }
        _ => (),
    }
    if !matches!(args[0].as_str(), "SEARCH.CREATE" | "SEARCH.DROP") {
        let name = args.get_mut(1).ok_or(invalid)?;
        match lookup(db, vec!["HGET".into(), ALIASES.into(), name.clone()]).await? {
            Reply::Data(v) if v.len() <= 128 => {
                *name = String::from_utf8(v).map_err(|_| invalid)?
            }
            Reply::Null => (),
            _ => return Err(invalid),
        }
    }
    let name = args.get(1).ok_or(invalid)?;
    match lookup(db, vec!["HEXISTS".into(), CATALOG.into(), name.clone()]).await? {
        Reply::Integer(1) if args[0] == "SEARCH.CREATE" => return Err("index already exists"),
        Reply::Integer(1) => return Ok(source_cmd(&args)),
        Reply::Integer(0) => (),
        _ => return Err("index metadata unavailable"),
    }
    let info = if matches!(
        args[0].as_str(),
        "SEARCH.QUERY" | "SEARCH.COUNT" | "SEARCH.AGGREGATE"
    ) {
        Some(lookup(db, vec!["FT.INFO".into(), args[1].clone()]).await?)
    } else {
        None
    };
    search::translate(args, info.as_ref())
}

pub async fn finish(db: &Backend, original: &[String], wire: &[String], reply: Reply) -> Reply {
    if wire.get(1).is_some_and(|s| s == SOURCE) {
        if listing(original) {
            return scan(original, reply);
        }
        if !matches!(
            wire[4].as_str(),
            "SEARCH.QUERY" | "SEARCH.COUNT" | "SEARCH.AGGREGATE"
        ) {
            return reply;
        }
        let Reply::Array(mut pair) = reply else {
            return reply;
        };
        let bad = || Reply::Error("invalid search snapshot".into());
        if pair.len() != 2 {
            return bad();
        }
        let rows = pair.pop().unwrap();
        let Some(Reply::Array(def)) = pair.pop() else {
            return bad();
        };
        let Some(create) = def
            .into_iter()
            .map(|v| {
                if let Reply::Data(b) = v {
                    String::from_utf8(b).ok()
                } else {
                    None
                }
            })
            .collect::<Option<Vec<_>>>()
        else {
            return bad();
        };
        return search::local(original, rows, &create).await;
    }
    match (original[0].to_ascii_uppercase().as_str(), reply) {
        ("SEARCH.ALIASADD", Reply::Integer(n)) => Reply::Integer(2 - n),
        ("SEARCH.LISTALIASES", Reply::Array(items)) => {
            let mut items = items.into_iter();
            let mut pairs = Vec::new();
            while let (Some(k), Some(v)) = (items.next(), items.next()) {
                pairs.push(Reply::Array(vec![k, v]))
            }
            Reply::Array(pairs)
        }
        ("SEARCH.WAITINDEXING", mut response) => loop {
            match search::convert(original, response).await {
                Reply::Null => tokio::time::sleep(Duration::from_millis(40)).await,
                result => return result,
            }
            response = lookup(db, wire.to_vec())
                .await
                .unwrap_or_else(|e| Reply::Error(e.into()));
        },
        (_, other) => search::convert(original, other).await,
    }
}

fn scan(args: &[String], reply: Reply) -> Reply {
    let Reply::Array(mut names) = reply else {
        return reply;
    };
    let invalid = || Reply::Error("invalid SEARCH scan".into());
    let Ok(offset) = args[1].parse::<usize>() else {
        return invalid();
    };
    let mut count = names.len().max(1);
    for pair in args[2..].as_chunks::<2>().0 {
        match pair[0].to_ascii_uppercase().as_str() {
            "TYPE" => (),
            "COUNT" => match pair[1].parse() {
                Ok(n) if n > 0 => count = n,
                _ => return invalid(),
            },
            "MATCH" => {
                let Ok(pattern) = crate::arrays::glob(&pair[1]) else {
                    return invalid();
                };
                let Ok(re) = regex::RegexBuilder::new(&format!("^{pattern}$"))
                    .size_limit(524288)
                    .build()
                else {
                    return invalid();
                };
                names.retain(
                    |v| matches!(v,Reply::Data(d) if re.is_match(&String::from_utf8_lossy(d))),
                );
            }
            _ => return invalid(),
        }
    }
    names.sort_by(|a, b| match (a, b) {
        (Reply::Data(a), Reply::Data(b)) => a.cmp(b),
        _ => std::cmp::Ordering::Equal,
    });
    let end = offset.saturating_add(count);
    let next = if end >= names.len() { 0 } else { end };
    Reply::Array(vec![
        Reply::Data(next.to_string().into_bytes()),
        Reply::Array(names.into_iter().skip(offset).take(count).collect()),
    ])
}
