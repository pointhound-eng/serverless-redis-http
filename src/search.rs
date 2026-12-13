//! Stateless translation of SDK SEARCH commands to Valkey Search (RESP2).
//! Field aliases encode the original type so any replica can use FT.INFO.
mod local;
mod metrics;
mod semantic;

use crate::resp::Reply;
use serde_json::Value;
use std::collections::BTreeMap;

type Result<T> = std::result::Result<T, &'static str>;
const INVALID: &str = "invalid SEARCH arguments";
const UNSUPPORTED: &str = "unsupported SEARCH command or option";
const BAD_REPLY: &str = "unexpected Valkey Search response";

fn data(s: &str) -> Reply {
    Reply::Data(s.as_bytes().to_vec())
}

fn text(r: &Reply) -> Result<&str> {
    match r {
        Reply::Data(v) => std::str::from_utf8(v).map_err(|_| BAD_REPLY),
        _ => Err(BAD_REPLY),
    }
}

fn array(r: &Reply) -> Result<&[Reply]> {
    match r {
        Reply::Array(v) => Ok(v),
        _ => Err(BAD_REPLY),
    }
}

fn get<'a>(r: &'a Reply, key: &str) -> Result<&'a Reply> {
    array(r)?
        .as_chunks::<2>()
        .0
        .iter()
        .find(|p| text(&p[0]) == Ok(key))
        .map(|p| &p[1])
        .ok_or(BAD_REPLY)
}

fn path(s: &str) -> Result<&str> {
    if s.len() <= 96
        && s.split('.').all(|part| {
            !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
    {
        Ok(s)
    } else {
        Err("unsupported SEARCH field path")
    }
}

fn field(alias: &str) -> Result<(&str, String)> {
    let (kind, name) = alias.split_once('_').ok_or(BAD_REPLY)?;
    if !matches!(
        kind,
        "TEXT" | "HYBRID" | "EXACT" | "KEYWORD" | "BOOL" | "DATE" | "FACET" | "I64" | "U64" | "F64"
    ) || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        || name.len() > 192
    {
        return Err(BAD_REPLY);
    }
    Ok((kind, name.replace("_d", ".").replace("_u", "_")))
}

fn take<'a>(args: &mut &'a [String]) -> Result<&'a str> {
    Ok(args.split_off_first().ok_or(INVALID)?)
}

fn number(s: &str, min: usize, max: usize) -> Result<usize> {
    s.parse()
        .ok()
        .filter(|n| (min..=max).contains(n))
        .ok_or(INVALID)
}

fn create(index: &str, mut args: &[String]) -> Result<Vec<String>> {
    let mut skip = false;
    loop {
        match take(&mut args)? {
            "SKIPINITIALSCAN" => skip = true,
            "EXISTSOK" => (),
            "ON" => break,
            _ => return Err(UNSUPPORTED),
        }
    }
    let source = take(&mut args)?;
    if !matches!(source, "HASH" | "JSON") || take(&mut args)? != "PREFIX" {
        return Err("SEARCH requires a HASH or JSON index with a prefix");
    }
    let count = number(take(&mut args)?, 1, 64)?;
    let mut out = vec![
        "FT.CREATE".into(),
        index.into(),
        "ON".into(),
        source.into(),
        "PREFIX".into(),
        count.to_string(),
    ];
    for _ in 0..count {
        out.push(take(&mut args)?.into());
    }
    if skip {
        out.push("SKIPINITIALSCAN".into());
    }
    if args.first().is_some_and(|s| s == "LANGUAGE") {
        take(&mut args)?;
        let language = take(&mut args)?;
        if language.is_empty() || !language.bytes().all(|b| b.is_ascii_alphabetic()) {
            return Err(INVALID);
        }
        out.extend(["LANGUAGE".into(), language.into()]);
    }
    if take(&mut args)? != "SCHEMA" || args.is_empty() {
        return Err(INVALID);
    }
    out.push("SCHEMA".into());
    let mut names = std::collections::BTreeSet::new();
    while !args.is_empty() {
        let name = path(take(&mut args)?)?;
        if !names.insert(name) || names.len() > 128 {
            return Err(INVALID);
        }
        let mut kind = take(&mut args)?;
        let mut from = name;
        let mut options = Vec::new();
        while let Some(next) = args.first() {
            match next.as_str() {
                "FAST" => options.push("SORTABLE".into()),
                "NOSTEM" if matches!(kind, "TEXT" | "HYBRID") => options.push("NOSTEM".into()),
                "NOTOKENIZE" if kind == "TEXT" => kind = "EXACT",
                "FROM" => {
                    take(&mut args)?;
                    from = path(take(&mut args)?)?;
                    continue;
                }
                _ => break,
            }
            take(&mut args)?;
        }
        let alias = format!("{kind}_{}", name.replace('_', "_u").replace('.', "_d"));
        out.extend([
            if source == "JSON" {
                format!("$.{from}")
            } else {
                from.into()
            },
            "AS".into(),
            alias,
        ]);
        match kind {
            "TEXT" | "HYBRID" => out.push("TEXT".into()),
            "F64" | "I64" | "U64" => out.push("NUMERIC".into()),
            "KEYWORD" | "BOOL" | "EXACT" | "DATE" | "FACET" => {
                out.extend(["TAG", "SEPARATOR", "\x1f", "CASESENSITIVE"].map(String::from))
            }
            _ => return Err("unsupported SEARCH field type"),
        }
        out.extend(options);
    }
    Ok(out)
}

type Schema<'a> = BTreeMap<String, &'a str>;
fn schema(info: &Reply) -> Result<Schema<'_>> {
    array(get(info, "attributes")?)?
        .iter()
        .map(|attr| {
            let alias = text(get(attr, "attribute")?)?;
            Ok((field(alias)?.1, alias))
        })
        .collect()
}

fn literal(value: &str) -> Result<String> {
    if value.trim().is_empty() || value.chars().any(char::is_control) {
        return Err(INVALID);
    }
    let mut result = String::new();
    for c in value.chars() {
        if c.is_ascii_punctuation() && c != '_' {
            result.push('\\');
        }
        result.push(c);
    }
    Ok(result)
}

fn predicate(alias: &str, op: &str, v: &Value) -> Result<String> {
    let (kind, _) = field(alias)?;
    let term = match (kind, op, v) {
        ("TEXT" | "HYBRID", "$eq", Value::String(s)) if s.chars().all(char::is_alphanumeric) => {
            format!("({})", literal(s)?)
        }
        ("TEXT" | "HYBRID", "$eq" | "$phrase", Value::String(s)) => {
            format!("(\"{}\")", literal(s)?)
        }
        ("TEXT" | "HYBRID", "$fuzzy", Value::String(s)) if s.chars().all(char::is_alphanumeric) => {
            format!("(%{}%)", literal(s)?)
        }
        ("KEYWORD" | "EXACT" | "FACET" | "DATE", "$eq", Value::String(s)) => {
            format!("{{{}}}", literal(s)?.replace(' ', "\\ "))
        }
        ("BOOL", "$eq", Value::Bool(b)) => format!("{{{b}}}"),
        ("U64" | "I64" | "F64", _, Value::Number(n)) => {
            if !n.as_f64().is_some_and(|x| {
                x.is_finite() && (kind == "F64" || x.abs() <= 9_007_199_254_740_991.0)
            }) {
                return Err("numeric SEARCH predicate outside exact range");
            }
            match op {
                "$eq" => format!("[{n} {n}]"),
                "$gt" => format!("[({n} +inf]"),
                "$gte" => format!("[{n} +inf]"),
                "$lt" => format!("[-inf ({n}]"),
                "$lte" => format!("[-inf {n}]"),
                _ => return Err(UNSUPPORTED),
            }
        }
        _ => return Err(UNSUPPORTED),
    };
    Ok(format!("@{alias}:{term}"))
}

fn filter(
    v: &Value,
    fields: &Schema,
    depth: usize,
    budget: &mut usize,
    any: bool,
) -> Result<String> {
    let obj = v.as_object().ok_or(INVALID)?;
    if depth > 12 || (depth > 0 && obj.is_empty()) {
        return Err(INVALID);
    }
    let mut parts = Vec::new();
    for (name, value) in obj {
        *budget = budget.checked_sub(1).ok_or("too many SEARCH clauses")?;
        if matches!(
            name.as_str(),
            "$or" | "$and" | "$must" | "$mustNot" | "$should"
        ) {
            if (name == "$should" && obj.keys().any(|key| key != "$should" && key != "$mustNot"))
                || (name == "$mustNot" && obj.len() == 1)
            {
                return Err(UNSUPPORTED);
            }
            let disjunction = matches!(name.as_str(), "$should" | "$or" | "$mustNot");
            let clauses = match value {
                Value::Array(a) if !a.is_empty() => a.as_slice(),
                Value::Object(_) => std::slice::from_ref(value),
                _ => return Err(INVALID),
            };
            let joined = clauses
                .iter()
                .map(|c| {
                    filter(
                        c,
                        fields,
                        depth + 1,
                        budget,
                        disjunction && value.is_object(),
                    )
                })
                .collect::<Result<Vec<_>>>()?
                .join(if disjunction { " | " } else { " " });
            parts.push(format!(
                "{}({joined})",
                if name == "$mustNot" { "-" } else { "" }
            ));
        } else {
            let alias = fields.get(name).ok_or("unknown SEARCH field or operator")?;
            let (op, arg) = match value {
                Value::Object(m) if m.len() == 1 => {
                    let (k, v) = m.iter().next().ok_or(INVALID)?;
                    (k.as_str(), v)
                }
                _ => ("$eq", value),
            };
            if op == "$in" {
                let values = arg.as_array().filter(|a| !a.is_empty()).ok_or(INVALID)?;
                *budget = budget
                    .checked_sub(values.len())
                    .ok_or("too many SEARCH clauses")?;
                let list = values
                    .iter()
                    .map(|v| predicate(alias, "$eq", v))
                    .collect::<Result<Vec<_>>>()?;
                parts.push(format!("({})", list.join(" | ")));
            } else {
                parts.push(predicate(alias, op, arg)?);
            }
        }
    }
    Ok(match parts.len() {
        0 => "*".into(),
        1 => parts.pop().ok_or(INVALID)?,
        _ => format!("({})", parts.join(if any { " | " } else { " " })),
    })
}

fn query(command: &str, index: &str, mut args: &[String], fields: Schema) -> Result<Vec<String>> {
    let json: Value = serde_json::from_str(take(&mut args)?).map_err(|_| INVALID)?;
    let expr = filter(&json, &fields, 0, &mut 128, false)?;
    let mut out = vec!["FT.SEARCH".into(), index.into(), expr];
    if command == "SEARCH.COUNT" && args.is_empty() {
        out.extend(["LIMIT", "0", "0"].map(String::from));
        return Ok(out);
    }
    if command == "SEARCH.AGGREGATE" && args.len() == 1 {
        out[0] = "FT.AGGREGATE".into();
        out.extend(["GROUPBY", "0"].map(String::from));
        let aggs: Value = serde_json::from_str(&args[0]).map_err(|_| INVALID)?;
        let map = aggs
            .as_object()
            .filter(|m| !m.is_empty() && m.len() <= 32)
            .ok_or(INVALID)?;
        for (name, spec) in map {
            let def = spec
                .as_object()
                .filter(|m| m.len() == 1)
                .ok_or(UNSUPPORTED)?;
            let (op, params) = def.iter().next().ok_or(INVALID)?;
            let reducer = match op.as_str() {
                "$min" => "MIN",
                "$max" => "MAX",
                "$avg" => "AVG",
                "$sum" => "SUM",
                "$cardinality" => "COUNT_DISTINCT",
                _ => return Err(UNSUPPORTED),
            };
            if params.as_object().is_none_or(|p| p.len() != 1) {
                return Err(UNSUPPORTED);
            }
            let field = fields
                .get(params["field"].as_str().ok_or(INVALID)?)
                .ok_or(INVALID)?;
            out.extend([
                "REDUCE".into(),
                reducer.into(),
                "1".into(),
                format!("@{field}"),
                "AS".into(),
                path(name)?.into(),
            ]);
        }
        return Ok(out);
    }
    if command != "SEARCH.QUERY" {
        return Err(INVALID);
    }
    out.push("WITHSCORES".into());
    let (mut offset, mut limit) = (0, 10);
    while !args.is_empty() {
        match take(&mut args)? {
            "LIMIT" => limit = number(take(&mut args)?, 1, 1000)?,
            "OFFSET" => offset = number(take(&mut args)?, 0, 10000)?,
            "NOCONTENT" => out.push("NOCONTENT".into()),
            "SELECT" => {
                let count = number(take(&mut args)?, 1, 128)?;
                out.extend(["RETURN".into(), count.to_string()]);
                for _ in 0..count {
                    out.push((*fields.get(take(&mut args)?).ok_or(INVALID)?).into());
                }
            }
            "ORDERBY" => {
                let alias = fields.get(take(&mut args)?).ok_or(INVALID)?;
                let direction = take(&mut args)?;
                if !matches!(direction, "ASC" | "DESC") {
                    return Err(INVALID);
                }
                out.extend(["SORTBY".into(), (*alias).into(), direction.into()]);
            }
            _ => return Err(UNSUPPORTED),
        }
    }
    out.extend([
        "LIMIT".into(),
        offset.to_string(),
        limit.to_string(),
        "DIALECT".into(),
        "2".into(),
    ]);
    Ok(out)
}

pub fn translate(args: Vec<String>, info: Option<&Reply>) -> Result<Vec<String>> {
    let [name, index, rest @ ..] = args.as_slice() else {
        return Err(UNSUPPORTED);
    };
    if index.is_empty()
        || index.len() > 128
        || args.len() > 1024
        || args.iter().map(String::len).sum::<usize>() > 32768
    {
        return Err(INVALID);
    }
    let name = name.to_ascii_uppercase();
    match name.as_str() {
        "SEARCH.CREATE" => create(index, rest),
        "SEARCH.DROP" if rest.is_empty() => Ok(vec!["FT.DROPINDEX".into(), index.clone()]),
        "SEARCH.DESCRIBE" | "SEARCH.WAITINDEXING" if rest.is_empty() => {
            Ok(vec!["FT.INFO".into(), index.clone()])
        }
        "SEARCH.QUERY" | "SEARCH.COUNT" | "SEARCH.AGGREGATE" => {
            let info = info.ok_or("missing SEARCH index schema")?;
            if matches!(info, Reply::Error(_)) {
                return Ok(vec!["FT.INFO".into(), index.clone()]);
            }
            if local::needed(&name, rest)? {
                let filter = serde_json::from_str(&rest[0]).map_err(|_| INVALID)?;
                let fields = schema(info)?;
                semantic::validate(&name, &filter, |name| {
                    fields
                        .get(name)
                        .is_some_and(|alias| alias.starts_with("HYBRID_"))
                })?;
                return Ok(vec![
                    "FT.SEARCH".into(),
                    index.clone(),
                    "*".into(),
                    "WITHSCORES".into(),
                    "LIMIT".into(),
                    "0".into(),
                    "513".into(),
                ]);
            }
            query(&name, index, rest, schema(info)?)
        }
        _ => Err(UNSUPPORTED),
    }
}

fn describe(info: &Reply) -> Result<Reply> {
    let definition = get(info, "index_definition")?;
    let prefixes = array(get(definition, "prefixes")?)?
        .iter()
        .map(|v| text(v).map(data))
        .collect::<Result<Vec<_>>>()?;
    let mut description = vec![];
    for attr in array(get(info, "attributes")?)? {
        let (kind, name) = field(text(get(attr, "attribute")?)?)?;
        let mut row = vec![
            data(&name),
            data(if kind == "EXACT" { "TEXT" } else { kind }),
        ];
        if kind == "EXACT" {
            row.push(data("NOTOKENIZE"));
        }
        for (key, option) in [("NO_STEM", "NOSTEM"), ("SORTABLE", "FAST")] {
            if get(attr, key).and_then(text) == Ok("1") {
                row.push(data(option));
            }
        }
        let source = text(get(attr, "identifier")?)?.trim_start_matches("$.");
        if source != name {
            row.extend([data("FROM"), data(source)]);
        }
        description.push(Reply::Array(row));
    }
    Ok(Reply::Array(vec![
        data("name"),
        data(text(get(info, "index_name")?)?),
        data("type"),
        data(text(get(definition, "key_type")?)?),
        data("prefixes"),
        Reply::Array(prefixes),
        data("language"),
        data(text(get(info, "language")?)?),
        data("schema"),
        Reply::Array(description),
    ]))
}

fn convert_inner(args: &[String], reply: Reply) -> Result<Reply> {
    let command = args.first().ok_or(INVALID)?.to_ascii_uppercase();
    if let Reply::Error(ref message) = reply {
        if message.contains("not found in database") {
            match command.as_str() {
                "SEARCH.WAITINDEXING" | "SEARCH.DROP" => return Ok(Reply::Integer(0)),
                "SEARCH.DESCRIBE" | "SEARCH.QUERY" => return Ok(Reply::Null),
                "SEARCH.COUNT" => return Ok(Reply::Integer(-1)),
                _ => (),
            }
        }
        if command == "SEARCH.CREATE"
            && args
                .iter()
                .skip(2)
                .take_while(|s| *s != "ON")
                .any(|s| s == "EXISTSOK")
            && message.ends_with("already exists.")
        {
            return Ok(data("OK"));
        }
        return Ok(reply);
    }
    match command.as_str() {
        "SEARCH.DESCRIBE" => describe(&reply),
        "SEARCH.WAITINDEXING" => {
            if text(get(&reply, "backfill_in_progress")?)? == "0"
                && text(get(&reply, "mutation_queue_size")?)? == "0"
            {
                Ok(Reply::Integer(1))
            } else {
                // The caller polls until the request deadline.
                Ok(Reply::Null)
            }
        }
        "SEARCH.DROP" => Ok(Reply::Integer(1)),
        "SEARCH.COUNT" | "SEARCH.QUERY" | "SEARCH.AGGREGATE" => {
            let Reply::Array(items) = reply else {
                return Err(BAD_REPLY);
            };
            let mut items = items.into_iter();
            let Some(Reply::Integer(total)) = items.next() else {
                return Err(BAD_REPLY);
            };
            if command == "SEARCH.COUNT" {
                return Ok(Reply::Integer(total));
            }
            if command == "SEARCH.AGGREGATE" {
                let Some(Reply::Array(values)) = items.next() else {
                    return Err("SEARCH aggregation has no matching documents");
                };
                let mut result = vec![];
                let mut values = values.into_iter();
                while let Some(name) = values.next() {
                    result.extend([
                        name,
                        Reply::Array(vec![data("value"), values.next().ok_or(BAD_REPLY)?]),
                    ]);
                }
                return Ok(Reply::Array(result));
            }
            let opts = args.get(3..).ok_or(INVALID)?;
            let option_tokens = opts.split(|s| s == "SELECT").next().ok_or(INVALID)?;
            let projected = option_tokens.len() != opts.len();
            let no_content = option_tokens.iter().any(|s| s == "NOCONTENT");
            let mut rows = vec![];
            while let Some(key) = items.next() {
                let mut row = vec![key, items.next().ok_or(BAD_REPLY)?];
                if !no_content {
                    let Some(Reply::Array(fields)) = items.next() else {
                        return Err(BAD_REPLY);
                    };
                    let mut fields = fields.into_iter();
                    let mut pairs = vec![];
                    while let Some(name) = fields.next() {
                        let name = if projected {
                            data(&field(text(&name)?)?.1)
                        } else {
                            name
                        };
                        pairs.push(Reply::Array(vec![name, fields.next().ok_or(BAD_REPLY)?]));
                    }
                    // SORTBY can append the indexed sort key next to the JSON root.
                    if !projected
                        && opts.iter().any(|s| s == "ORDERBY")
                        && pairs
                            .iter()
                            .any(|p| matches!(p,Reply::Array(v) if text(&v[0])==Ok("$")))
                    {
                        pairs.retain(|p| matches!(p,Reply::Array(v) if text(&v[0])==Ok("$")));
                    }
                    row.push(Reply::Array(pairs));
                }
                rows.push(Reply::Array(row));
            }
            Ok(Reply::Array(rows))
        }
        _ => Ok(reply),
    }
}

pub async fn local(args: &[String], reply: Reply, create: &[String]) -> Reply {
    if matches!(reply, Reply::Error(_)) {
        return reply;
    }
    local::run(args, reply, create)
        .await
        .unwrap_or_else(|err| Reply::Error(err.into()))
}

pub async fn convert(args: &[String], reply: Reply) -> Reply {
    if let [name, _, rest @ ..] = args
        && local::needed(&name.to_ascii_uppercase(), rest) == Ok(true)
        && !matches!(reply, Reply::Error(_))
    {
        return local(args, reply, &[]).await;
    }
    convert_inner(args, reply).unwrap_or_else(|err| Reply::Error(err.into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_filter_and_escaped_literals() {
        let fields = Schema::from([("name".into(), "TEXT_name"), ("price".into(), "I64_price")]);
        let expr = filter(
            &serde_json::json!({"$or":[{"name":"(hello)"},{"price":{"$gte":1}}]}),
            &fields,
            0,
            &mut 128,
            false,
        )
        .unwrap();
        assert_eq!(expr, r#"(@TEXT_name:("\(hello\)") | @I64_price:[1 +inf])"#);
        for bad in [
            serde_json::json!({"name":{"$regex":"."}}),
            serde_json::json!({"title":"unknown"}),
            serde_json::json!({"price":{"$in":vec![3;129]}}),
            serde_json::json!({"price":9007199254740993_i64}),
            serde_json::json!({"$and":[]}),
        ] {
            assert!(filter(&bad, &fields, 0, &mut 128, false).is_err());
        }
    }

    #[test]
    fn schema_aliases_are_reversible_and_options_are_checked() {
        let cmd = "SEARCH.CREATE idx ON JSON PREFIX 1 product: SCHEMA nested.a_d TEXT FAST FROM title cost U64";
        let args = cmd.split_whitespace().map(String::from).collect::<Vec<_>>();
        let translated = translate(args.clone(), None).unwrap();
        assert_eq!(
            translated.join(" "),
            "FT.CREATE idx ON JSON PREFIX 1 product: SCHEMA $.title AS TEXT_nested_da_ud TEXT SORTABLE $.cost AS U64_cost NUMERIC"
        );
        assert_eq!(field(&translated[10]).unwrap().1, "nested.a_d");
        for n in 0..=9 {
            assert!(translate(args[..n].to_vec(), None).is_err());
        }
        assert!(translate(vec!["SEARCH.DROP".into(), "idx".into(), "DD".into()], None).is_err());
    }
}
