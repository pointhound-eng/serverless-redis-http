//! Operations that cannot be expressed in the native search dialect run on a
//! bounded, complete candidate set. Never paginate before filtering or ranking.
use super::{BAD_REPLY, INVALID, Reply, Result, UNSUPPORTED, data, number, path, take, text};
use regex::{Regex, RegexBuilder};
use serde_json::{Value, json};
use std::{cmp::Ordering, collections::BTreeMap};

pub(super) const LIMIT: &str = "local SEARCH work limit exceeded";

fn advanced(v: &Value) -> bool {
    match v {
        Value::Object(m) => m.iter().any(|(k, v)| match k.as_str() {
            "$regex" | "$smart" | "$rrf" | "$ann" | "$standard" | "$boost" | "$should" => true,
            "$fuzzy" | "$phrase" => v.is_object(),
            "$gt" | "$lt" | "$gte" | "$lte" => v.is_string() || m.len() > 1,
            _ => advanced(v),
        }),
        Value::Array(a) => a.iter().any(advanced),
        _ => false,
    }
}

pub(super) fn needed(command: &str, args: &[String]) -> Result<bool> {
    if !matches!(
        command,
        "SEARCH.QUERY" | "SEARCH.COUNT" | "SEARCH.AGGREGATE"
    ) {
        return Ok(false);
    }
    let (filter, opts) = args.split_first().ok_or(INVALID)?;
    if advanced(&serde_json::from_str(filter).map_err(|_| INVALID)?)
        || opts
            .iter()
            .any(|s| matches!(s.as_str(), "SCOREFUNC" | "HIGHLIGHT"))
    {
        return Ok(true);
    }
    if command == "SEARCH.AGGREGATE" {
        let specs: Value =
            serde_json::from_str(opts.first().ok_or(INVALID)?).map_err(|_| INVALID)?;
        return Ok(specs.as_object().ok_or(INVALID)?.values().any(|s| {
            s.as_object().is_none_or(|m| {
                m.len() != 1
                    || m.iter().any(|(op, v)| {
                        !matches!(
                            op.as_str(),
                            "$min" | "$max" | "$avg" | "$sum" | "$cardinality"
                        ) || v.get("missing").is_some()
                    })
            })
        }));
    }
    Ok(false)
}

pub(super) struct Row {
    key: String,
    pub(super) doc: Value,
    score: f64,
}

pub(super) fn lookup<'a>(doc: &'a Value, name: &str) -> Option<&'a Value> {
    doc.get(name)
        .or_else(|| name.split('.').try_fold(doc, |v, k| v.get(k)))
}

fn read_rows(reply: Reply) -> Result<Vec<Row>> {
    let Reply::Array(items) = reply else {
        return Err(BAD_REPLY);
    };
    let mut items = items.into_iter();
    let Some(Reply::Integer(n)) = items.next() else {
        return Err(BAD_REPLY);
    };
    if !(0..=512).contains(&n) || items.len() != n as usize * 3 {
        return Err("local SEARCH requires at most 512 complete candidates");
    }
    let mut rows = Vec::with_capacity(n as usize);
    let mut size = 0;
    while let Some(key) = items.next() {
        let key = text(&key)?.to_owned();
        let score = match items.next() {
            Some(Reply::Integer(n)) => n as f64,
            Some(v) => text(&v)?.parse().map_err(|_| BAD_REPLY)?,
            None => return Err(BAD_REPLY),
        };
        let Some(Reply::Array(values)) = items.next() else {
            return Err(BAD_REPLY);
        };
        let mut values = values.into_iter();
        let mut doc = json!({});
        while let Some(k) = values.next() {
            let v = values.next().ok_or(BAD_REPLY)?;
            let k = text(&k)?;
            let raw = text(&v)?;
            size += k.len() + raw.len();
            if size > 1024 * 1024 {
                return Err(LIMIT);
            }
            if k == "$" && values.len() == 0 && doc.as_object().is_some_and(|m| m.is_empty()) {
                doc = serde_json::from_str(raw).map_err(|_| BAD_REPLY)?;
                break;
            }
            doc[k] = serde_json::from_str(raw).unwrap_or_else(|_| Value::String(raw.into()));
        }
        if doc.is_object() {
            rows.push(Row { key, doc, score });
        }
    }
    Ok(rows)
}

pub(super) fn charge(budget: &mut usize, cost: usize) -> Result<()> {
    *budget = budget.checked_sub(cost).ok_or(LIMIT)?;
    Ok(())
}

fn fuzzy(
    a: &str,
    b: &str,
    prefix: bool,
    transpose: bool,
    dist: usize,
    budget: &mut usize,
) -> Result<bool> {
    if a.len() > 128 || b.len() > 512 || dist > 3 || a.is_empty() {
        return Err(LIMIT);
    }
    charge(budget, (a.len() + 1) * (b.len() + 1))?;
    let a: Vec<_> = a.chars().collect();
    let b: Vec<_> = b.chars().collect();
    let mut prev: Vec<_> = (0..=b.len()).collect();
    let mut older = prev.clone();
    for (i, ca) in a.iter().enumerate() {
        let mut next = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            let mut edits = (prev[j] + usize::from(ca != cb))
                .min(prev[j + 1] + 1)
                .min(next[j] + 1);
            if transpose && i > 0 && j > 0 && a[i - 1] == *cb && b[j - 1] == *ca {
                edits = edits.min(older[j - 1] + 1);
            }
            next.push(edits);
        }
        older = prev;
        prev = next;
    }
    Ok(if prefix {
        prev.iter().any(|x| *x <= dist)
    } else {
        prev[b.len()] <= dist
    })
}

pub(super) fn compare(a: &Value, b: &Value) -> Ordering {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => x.total_cmp(&y),
        _ => a.as_str().cmp(&b.as_str()),
    }
}

#[derive(Default)]
pub(super) struct Matcher {
    patterns: BTreeMap<String, Regex>,
    fields: BTreeMap<String, (String, String)>,
    budget: usize,
}

impl Matcher {
    fn new(create: &[String]) -> Result<Self> {
        let mut this = Self {
            budget: 4_000_000,
            ..Self::default()
        };
        if let Some(pos) = create
            .iter()
            .enumerate()
            .skip(3)
            .find_map(|(i, s)| (s == "SCHEMA").then_some(i))
        {
            let mut args = &create[pos + 1..];
            while !args.is_empty() {
                let name = take(&mut args)?;
                let mut kind = take(&mut args)?;
                let mut source = name;
                while let Some(next) = args.first() {
                    match next.as_str() {
                        "FROM" => {
                            take(&mut args)?;
                            source = take(&mut args)?;
                            continue;
                        }
                        "FAST" | "NOSTEM" => (),
                        "NOTOKENIZE" => kind = "KEYWORD",
                        _ => break,
                    }
                    take(&mut args)?;
                }
                this.fields
                    .insert(name.into(), (kind.into(), source.into()));
            }
        }
        Ok(this)
    }

    fn test(&mut self, actual: &Value, kind: &str, op: &str, expected: &Value) -> Result<bool> {
        charge(&mut self.budget, 1)?;
        if let Some(values) = actual.as_array() {
            for v in values {
                if self.test(v, kind, op, expected)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if op == "$in" {
            for v in expected.as_array().ok_or(INVALID)? {
                if self.test(actual, kind, "$eq", v)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if matches!(op, "$lt" | "$lte" | "$gt" | "$gte") {
            if !(actual.is_string() && expected.is_string()
                || actual.is_number() && expected.is_number())
            {
                return Ok(false);
            }
            let ord = compare(actual, expected);
            return Ok(match op {
                "$lt" => ord.is_lt(),
                "$lte" => ord.is_le(),
                "$gt" => ord.is_gt(),
                _ => ord.is_ge(),
            });
        }
        if op == "$eq" && (!actual.is_string() || matches!(kind, "KEYWORD" | "DATE" | "FACET")) {
            return Ok(
                actual == expected || actual.is_number() && actual.as_f64() == expected.as_f64()
            );
        }
        let Some(value) = actual.as_str() else {
            return Ok(false);
        };
        let needle = expected
            .as_str()
            .or_else(|| expected["value"].as_str())
            .ok_or(INVALID)?;
        charge(&mut self.budget, value.len() + needle.len())?;
        if op == "$regex" {
            if needle.len() > 256 || self.patterns.len() > 16 {
                return Err(LIMIT);
            }
            if !self.patterns.contains_key(needle) {
                let regex = RegexBuilder::new(needle)
                    .size_limit(128 * 1024)
                    .dfa_size_limit(256 * 1024)
                    .case_insensitive(true)
                    .build()
                    .map_err(|_| "invalid SEARCH regex")?;
                self.patterns.insert(needle.into(), regex);
            }
            return Ok(self.patterns[needle].is_match(value));
        }
        let value = value.to_lowercase();
        let needle = needle.to_lowercase();
        let words = |c: char| !c.is_alphanumeric() && c != '_';
        let tokens: Vec<_> = value.split(words).filter(|s| !s.is_empty()).collect();
        let prefix = expected["prefix"].as_bool().unwrap_or(false);
        match op {
            "$fuzzy" | "$smart" => {
                let distance = expected["distance"].as_u64().unwrap_or(1) as usize;
                let transpose = expected["transpositionCostOne"].as_bool().unwrap_or(true);
                for token in tokens {
                    if fuzzy(
                        &needle,
                        token,
                        prefix,
                        transpose,
                        distance,
                        &mut self.budget,
                    )? {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            "$eq" | "$phrase" => {
                let parts: Vec<_> = needle.split(words).filter(|s| !s.is_empty()).collect();
                if parts.is_empty() {
                    return Err(INVALID);
                }
                let slop = expected["slop"].as_u64().unwrap_or(0).min(64) as usize;
                for i in 0..tokens.len() {
                    let mut j = 0;
                    for token in tokens[i..].iter().take(parts.len() + slop) {
                        charge(&mut self.budget, 1)?;
                        if *token == parts[j]
                            || prefix && j + 1 == parts.len() && token.starts_with(parts[j])
                        {
                            j += 1;
                            if j == parts.len() {
                                return Ok(true);
                            }
                        }
                    }
                }
                Ok(false)
            }
            _ => Err(UNSUPPORTED),
        }
    }

    pub(super) fn score(
        &mut self,
        doc: &Value,
        filter: &Value,
        depth: usize,
        any: bool,
    ) -> Result<Option<f64>> {
        if depth > 12 {
            return Err(LIMIT);
        }
        let object = filter.as_object().ok_or(INVALID)?;
        let mut score = 0.;
        let mut matched = false;
        for (name, v) in object {
            charge(&mut self.budget, 1)?;
            if name == "$boost" {
                continue;
            }
            let value = if name.starts_with('$') {
                let union = matches!(name.as_str(), "$or" | "$should" | "$mustNot");
                if !union && !matches!(name.as_str(), "$must" | "$and") {
                    return Err(UNSUPPORTED);
                }
                let mut total = 0.;
                let mut hits = 0;
                let clauses = v
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or(std::slice::from_ref(v));
                for clause in clauses {
                    if let Some(s) = self.score(doc, clause, depth + 1, union && v.is_object())? {
                        total += s;
                        hits += 1;
                    }
                }
                if name == "$mustNot" {
                    if hits > 0 {
                        return Ok(None);
                    }
                    continue;
                }
                if name == "$should" && object.contains_key("$must") {
                    score += total;
                    continue;
                }
                (if union {
                    hits > 0
                } else {
                    hits == clauses.len()
                })
                .then_some(total)
            } else {
                let (kind, source) = self
                    .fields
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| ("TEXT".into(), name.clone()));
                let actual = lookup(doc, &source).unwrap_or(&Value::Null);
                let mut pass = !actual.is_null();
                if let Some(ops) = v.as_object() {
                    for (op, expected) in ops {
                        if op != "$boost" {
                            pass = pass && self.test(actual, &kind, op, expected)?;
                        }
                    }
                } else {
                    pass = pass && self.test(actual, &kind, "$eq", v)?;
                }
                pass.then_some(v["$boost"].as_f64().unwrap_or(1.))
            };
            if let Some(s) = value {
                score += s;
                matched = true;
            } else if !any {
                return Ok(None);
            }
        }
        Ok((object.is_empty() || matched)
            .then_some(score.max(1.) * filter["$boost"].as_f64().unwrap_or(1.)))
    }
}

fn float(s: &str) -> Result<f64> {
    s.parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .ok_or(INVALID)
}

#[derive(Default)]
struct Options<'a> {
    order: Option<(&'a str, bool)>,
    fields: Option<Vec<&'a str>>,
    highlights: Vec<&'a str>,
    tags: Option<(&'a str, &'a str)>,
    scoring: Vec<&'a str>,
    limit: usize,
    offset: usize,
}

fn names<'a>(args: &mut &'a [String]) -> Result<Vec<&'a str>> {
    (0..number(take(args)?, 1, 128)?)
        .map(|_| path(take(args)?))
        .collect()
}

fn options(mut args: &[String]) -> Result<Options<'_>> {
    let mut opts = Options {
        limit: 10,
        ..Default::default()
    };
    while !args.is_empty() {
        match take(&mut args)? {
            "LIMIT" => opts.limit = number(take(&mut args)?, 1, 1000)?,
            "OFFSET" => opts.offset = number(take(&mut args)?, 0, 10000)?,
            "NOCONTENT" => opts.fields = Some(vec![]),
            "SELECT" => opts.fields = Some(names(&mut args)?),
            "ORDERBY" => {
                let name = path(take(&mut args)?)?;
                let desc = match take(&mut args)? {
                    "ASC" => false,
                    "DESC" => true,
                    _ => return Err(INVALID),
                };
                opts.order = Some((name, desc));
            }
            "SCOREFUNC" => {
                while args
                    .first()
                    .is_some_and(|s| !matches!(s.as_str(), "HIGHLIGHT" | "SELECT"))
                {
                    opts.scoring.push(take(&mut args)?);
                    opts.scoring.push(take(&mut args)?);
                    if opts.scoring.len() > 64 {
                        return Err(LIMIT);
                    }
                }
                if opts.scoring.is_empty() {
                    return Err(INVALID);
                }
            }
            "HIGHLIGHT" => {
                if take(&mut args)? != "FIELDS" {
                    return Err(INVALID);
                }
                if args.first().is_some_and(|n| n == "0") {
                    take(&mut args)?;
                } else {
                    opts.highlights = names(&mut args)?;
                }
                if args.first().is_some_and(|s| s == "TAGS") {
                    take(&mut args)?;
                    let (a, b) = (take(&mut args)?, take(&mut args)?);
                    if a.len() + b.len() > 128 {
                        return Err(LIMIT);
                    }
                    opts.tags = Some((a, b));
                }
            }
            _ => return Err(INVALID),
        }
    }
    Ok(opts)
}

fn score_function(doc: &Value, score: f64, args: &[&str]) -> Result<f64> {
    if !score.is_finite() {
        return Err(INVALID);
    }
    if args.is_empty() {
        return Ok(score);
    }
    let (mut mode, mut combine) = ("MULTIPLY", "MULTIPLY");
    let mut fields = Vec::new();
    for &[key, v] in args.as_chunks::<2>().0 {
        match key {
            "SCOREMODE" => mode = v,
            "COMBINEMODE" => combine = v,
            "FIELDVALUE" => fields.push((path(v)?, "NONE", 1., 0.)),
            _ => {
                let (_, modifier, factor, missing) = fields.last_mut().ok_or(INVALID)?;
                match key {
                    "MODIFIER" => *modifier = v,
                    "FACTOR" => *factor = float(v)?,
                    "MISSING" => *missing = float(v)?,
                    _ => return Err(INVALID),
                }
            }
        }
    }
    if fields.is_empty() {
        return Err(INVALID);
    }
    let mut acc = if combine == "MULTIPLY" { 1. } else { 0. };
    for (name, op, factor, missing) in fields {
        let n = lookup(doc, name).and_then(Value::as_f64).unwrap_or(missing) * factor;
        let x = match op {
            "NONE" => n,
            "LOG" => n.log10(),
            "LOG1P" => (n + 1.).log10(),
            "LOG2P" => (n + 2.).log10(),
            "LN" => n.ln(),
            "LN1P" => n.ln_1p(),
            "LN2P" => (n + 2.).ln(),
            "SQUARE" => n * n,
            "SQRT" => n.sqrt(),
            "RECIPROCAL" => n.recip(),
            _ => return Err(INVALID),
        };
        match combine {
            "SUM" => acc += x,
            "MULTIPLY" => acc *= x,
            _ => return Err(INVALID),
        }
    }
    let result = match mode {
        "SUM" => score + acc,
        "MULTIPLY" => score * acc,
        "REPLACE" => acc,
        _ => return Err(INVALID),
    };
    if !result.is_finite() {
        return Err(INVALID);
    }
    Ok(result)
}

fn highlights<'a>(opts: &Options<'a>, filter: &Value) -> Result<Vec<(&'a str, Regex)>> {
    let mut result = Vec::new();
    for &name in &opts.highlights {
        let predicate = &filter[name];
        let term = predicate
            .as_str()
            .or_else(|| predicate["$eq"].as_str())
            .or_else(|| predicate["$phrase"].as_str())
            .or_else(|| predicate["$phrase"]["value"].as_str());
        let Some(term) = term else { continue };
        if term.len() > 256 || term.is_empty() || result.len() >= 16 {
            return Err(LIMIT);
        }
        let pattern = RegexBuilder::new(&regex::escape(term))
            .case_insensitive(true)
            .build()
            .map_err(|_| INVALID)?;
        result.push((name, pattern));
    }
    Ok(result)
}

fn highlight(
    doc: &mut Value,
    patterns: &[(&str, Regex)],
    opts: &Options,
    budget: &mut usize,
) -> Result<()> {
    let (pre, post) = opts.tags.unwrap_or(("<em>", "</em>"));
    for (name, pattern) in patterns {
        let Some(target) = name.split('.').try_fold(&mut *doc, |v, key| v.get_mut(key)) else {
            continue;
        };
        let Some(value) = target.as_str() else {
            continue;
        };
        charge(budget, value.len())?;
        let mut tagged = String::new();
        let mut last = 0;
        for found in pattern.find_iter(value) {
            charge(budget, pre.len() + post.len() + 1)?;
            tagged.push_str(&value[last..found.start()]);
            tagged.push_str(pre);
            tagged.push_str(found.as_str());
            tagged.push_str(post);
            last = found.end();
        }
        tagged.push_str(&value[last..]);
        *target = Value::String(tagged);
    }
    Ok(())
}

fn render(
    mut row: Row,
    opts: &Options,
    patterns: &[(&str, Regex)],
    budget: &mut usize,
) -> Result<Reply> {
    let mut result = vec![data(&row.key), data(&row.score.to_string())];
    highlight(&mut row.doc, patterns, opts, budget)?;
    let mut pairs = Vec::new();
    if let Some(names) = &opts.fields {
        if names.is_empty() {
            return Ok(Reply::Array(result));
        }
        for name in names {
            if let Some(value) = lookup(&row.doc, name) {
                let s = value.to_string();
                charge(budget, s.len() + name.len())?;
                pairs.push(Reply::Array(vec![data(name), data(&s)]));
            }
        }
    } else {
        let s = row.doc.to_string();
        charge(budget, s.len())?;
        pairs.push(Reply::Array(vec![data("$"), data(&s)]));
    }
    result.push(Reply::Array(pairs));
    Ok(Reply::Array(result))
}

pub(super) async fn run(args: &[String], reply: Reply, create: &[String]) -> Result<Reply> {
    let [command, _, query, rest @ ..] = args else {
        return Err(INVALID);
    };
    if args.iter().map(String::len).sum::<usize>() > 32768 || args.len() > 1024 {
        return Err(LIMIT);
    }
    let command = command.to_ascii_uppercase();
    let filter: Value = serde_json::from_str(query).map_err(|_| INVALID)?;
    let mut matcher = Matcher::new(create)?;
    if !create.is_empty() {
        super::semantic::validate(&command, &filter, |name| {
            matcher
                .fields
                .get(name)
                .is_some_and(|(kind, _)| kind == "HYBRID")
        })?;
    }
    let opts = if command == "SEARCH.QUERY" {
        options(rest)?
    } else {
        Options {
            limit: 512,
            ..Default::default()
        }
    };
    let candidates = read_rows(reply)?;
    let scores = super::semantic::rank(&candidates, &filter, &mut matcher, opts.limit).await?;
    let mut rows = vec![];
    for (mut row, score) in candidates.into_iter().zip(scores) {
        if let Some(score) = score {
            row.score = score_function(&row.doc, score, &opts.scoring)?;
            rows.push(row);
        }
    }
    if command == "SEARCH.COUNT" && rest.is_empty() {
        return Ok(Reply::Integer(rows.len() as i64));
    }
    if command == "SEARCH.AGGREGATE" && rest.len() == 1 {
        let defs = serde_json::from_str(&rest[0]).map_err(|_| INVALID)?;
        return super::metrics::aggregate(&rows, &defs);
    }
    if command != "SEARCH.QUERY" {
        return Err(INVALID);
    }
    rows.sort_by(|a, b| {
        if let Some((field, desc)) = opts.order {
            let order = compare(
                lookup(&a.doc, field).unwrap_or(&Value::Null),
                lookup(&b.doc, field).unwrap_or(&Value::Null),
            );
            if desc { order.reverse() } else { order }
        } else {
            b.score.total_cmp(&a.score).then_with(|| a.key.cmp(&b.key))
        }
    });
    let patterns = highlights(&opts, &filter)?;
    let mut budget = 2 * 1024 * 1024;
    let output = rows
        .into_iter()
        .skip(opts.offset)
        .take(opts.limit)
        .map(|row| render(row, &opts, &patterns, &mut budget))
        .collect::<Result<Vec<_>>>()?;
    Ok(Reply::Array(output))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_candidates_never_produce_partial_counts() {
        for n in [-1, 1, 513] {
            assert!(read_rows(Reply::Array(vec![Reply::Integer(n)])).is_err());
        }
        assert!(
            read_rows(Reply::Array(vec![Reply::Integer(0)]))
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn semantic_search_requires_indexed_hybrid_fields_even_in_fusion() {
        let filter = json!({"$rrf":{"retrievers":[{"title":"hello"},{"$ann":{"field":"private","query":"hello"}}]}});
        assert!(
            crate::search::semantic::validate("SEARCH.QUERY", &filter, |f| f == "title").is_err()
        );
        assert!(crate::search::semantic::validate("SEARCH.COUNT", &filter, |_| true).is_err());
    }

    #[test]
    fn local_filter_and_aggregate_budgets_are_enforced() {
        let mut matcher = Matcher::new(&[]).unwrap();
        let doc = json!({"text":"data"});
        assert!(
            matcher
                .score(&doc, &json!({"text":{"$regex":"x".repeat(257)}}), 0, false)
                .is_err()
        );
        let mut filter = json!({"text":"data"});
        for _ in 0..14 {
            filter = json!({"$and":[filter]});
        }
        assert!(matcher.score(&doc, &filter, 0, false).is_err());
        let mut spec = json!({"m":{"$sum":{"field":"price"}}});
        for _ in 0..6 {
            spec = json!({"m":{"$terms":{"field":"text"},"$aggs":spec}});
        }
        let row = Row {
            key: "k".into(),
            doc,
            score: 1.,
        };
        assert!(crate::search::metrics::aggregate(&[row], &spec).is_err());
    }
}
