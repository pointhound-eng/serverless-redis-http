use crate::{backend::Backend, resp::Reply, search};
use std::time::Duration;

const ALIASES: &str = "__srh:search:aliases";

async fn lookup(db: &Backend, cmd: Vec<String>) -> Result<Reply, &'static str> {
    db.execute(&[cmd], false)
        .await
        .map_err(|_| "index lookup failed")?
        .pop()
        .ok_or("empty lookup response")
}

pub async fn prepare(db: &Backend, mut args: Vec<String>) -> Result<Vec<String>, &'static str> {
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
            if !matches!(
                lookup(db, vec!["FT.INFO".into(), args[2].clone()]).await?,
                Reply::Array(_)
            ) {
                return Err("unknown alias target");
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
        "SEARCH.CREATE" | "SEARCH.DROP" => return search::translate(args, None),
        _ => (),
    }
    let name = args.get_mut(1).ok_or(invalid)?;
    match lookup(db, vec!["HGET".into(), ALIASES.into(), name.clone()]).await? {
        Reply::Data(v) if v.len() <= 128 => *name = String::from_utf8(v).map_err(|_| invalid)?,
        Reply::Null => (),
        _ => return Err(invalid),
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
            match search::convert(original, response) {
                Reply::Null => tokio::time::sleep(Duration::from_millis(40)).await,
                result => return result,
            }
            response = lookup(db, wire.to_vec())
                .await
                .unwrap_or_else(|e| Reply::Error(e.into()));
        },
        (_, other) => search::convert(original, other),
    }
}
