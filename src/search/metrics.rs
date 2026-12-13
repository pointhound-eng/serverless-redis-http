//! Aggregate a complete local result set. Bound both grouping depth and work:
//! overlapping ranges can otherwise multiply the same rows at each level.
use super::local::{LIMIT, Row, charge, lookup};
use super::{INVALID, Reply, Result, UNSUPPORTED, data, path};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

type Docs<'a> = [&'a Value];

fn wire(value: &Value, budget: &mut usize) -> Result<Reply> {
    charge(budget, 64)?;
    Ok(match value {
        Value::Object(map) => {
            let mut fields = vec![];
            for (k, v) in map {
                charge(budget, k.len() + 64)?;
                fields.extend([data(k), wire(v, budget)?]);
            }
            Reply::Array(fields)
        }
        Value::Array(values) => Reply::Array(
            values
                .iter()
                .map(|v| wire(v, budget))
                .collect::<Result<_>>()?,
        ),
        Value::String(s) => {
            charge(budget, s.len())?;
            data(s)
        }
        Value::Number(n) => data(&n.as_f64().ok_or(INVALID)?.to_string()),
        Value::Null => Reply::Null,
        Value::Bool(b) => data(&b.to_string()),
    })
}

pub(super) fn aggregate(rows: &[Row], defs: &Value) -> Result<Reply> {
    let docs = rows.iter().map(|r| &r.doc).collect::<Vec<_>>();
    let result = collect(&docs, defs, 0, &mut 32_768)?;
    wire(&result, &mut 2_097_152)
}

fn collect(docs: &Docs, defs: &Value, depth: usize, budget: &mut usize) -> Result<Value> {
    let map = defs
        .as_object()
        .filter(|m| !m.is_empty() && m.len() <= 32)
        .ok_or(INVALID)?;
    if depth > 4 {
        return Err(LIMIT);
    }
    let mut out = json!({});
    for (name, spec) in map {
        path(name)?;
        charge(budget, docs.len() + 16)?;
        let nested = spec.get("$aggs");
        let config = spec
            .as_object()
            .filter(|m| m.len() == 1 + usize::from(nested.is_some()))
            .ok_or(UNSUPPORTED)?;
        let (op, args) = config.iter().find(|(k, _)| *k != "$aggs").ok_or(INVALID)?;
        let field = path(args["field"].as_str().ok_or(INVALID)?)?;
        out[name] = match op.as_str() {
            "$terms" | "$range" | "$histogram" => {
                let mut buckets = vec![];
                let mut result = json!({});
                let mut groups = Vec::new();
                if op == "$range" {
                    let ranges = args["ranges"]
                        .as_array()
                        .filter(|a| !a.is_empty() && a.len() <= 64)
                        .ok_or(INVALID)?;
                    for range in ranges {
                        charge(budget, docs.len() + 1)?;
                        let bound = |key: &str| {
                            range
                                .get(key)
                                .map(|v| v.as_f64().ok_or(INVALID))
                                .transpose()
                        };
                        let (lo, hi) = (bound("from")?, bound("to")?);
                        let show =
                            |x: Option<f64>| x.map(|n| n.to_string()).unwrap_or_else(|| "*".into());
                        let mut bucket = json!({"key":format!("{}-{}",show(lo),show(hi))});
                        if let Some(n) = lo {
                            bucket["from"] = json!(n);
                        }
                        if let Some(n) = hi {
                            bucket["to"] = json!(n);
                        }
                        let subset = docs
                            .iter()
                            .copied()
                            .filter(|doc| {
                                lookup(doc, field).and_then(Value::as_f64).is_some_and(|x| {
                                    lo.is_none_or(|min| x >= min) && hi.is_none_or(|max| x < max)
                                })
                            })
                            .collect::<Vec<_>>();
                        groups.push((bucket, subset));
                    }
                } else {
                    let mut by_key: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
                    for doc in docs {
                        let Some(v) = lookup(doc, field) else {
                            continue;
                        };
                        if !matches!(v, Value::Number(_) | Value::String(_) | Value::Bool(_)) {
                            return Err(UNSUPPORTED);
                        }
                        let key = if op == "$histogram" {
                            let interval = args["interval"]
                                .as_f64()
                                .filter(|x| *x > 0.)
                                .ok_or(INVALID)?;
                            json!((v.as_f64().ok_or(INVALID)? / interval).floor() * interval)
                                .to_string()
                        } else {
                            v.to_string()
                        };
                        if key.len() > 512 {
                            return Err(LIMIT);
                        }
                        by_key.entry(key).or_default().push(doc);
                    }
                    for (key, subset) in by_key {
                        let value: Value = serde_json::from_str(&key).map_err(|_| INVALID)?;
                        groups.push((json!({"key":value}), subset));
                    }
                    if op == "$histogram" {
                        groups.sort_by(|a, b| super::local::compare(&a.0["key"], &b.0["key"]));
                    } else {
                        let size = args["size"].as_u64().unwrap_or(10) as usize;
                        groups.sort_by_key(|(_, v)| std::cmp::Reverse(v.len()));
                        let other: usize = groups.iter().skip(size).map(|(_, v)| v.len()).sum();
                        groups.truncate(size);
                        result["sumOtherDocCount"] = json!(other);
                        result["docCountErrorUpperBound"] = json!(0);
                    }
                }
                for (mut bucket, subset) in groups {
                    charge(budget, 4)?;
                    bucket["docCount"] = json!(subset.len());
                    if let Some(nested) = nested {
                        let stats = collect(&subset, nested, depth + 1, budget)?;
                        for (k, v) in stats.as_object().ok_or(INVALID)? {
                            bucket[k] = v.clone();
                        }
                    }
                    buckets.push(bucket);
                }
                result["buckets"] = Value::Array(buckets);
                result
            }
            _ if nested.is_some() => return Err(UNSUPPORTED),
            "$facet" => {
                let prefix = args["path"]
                    .as_str()
                    .filter(|s| s.starts_with('/') && s.len() <= 256)
                    .ok_or(INVALID)?;
                let levels = args["depth"].as_u64().unwrap_or(1);
                if !(1..=6).contains(&levels) {
                    return Err(LIMIT);
                }
                facet(docs, field, prefix, args, levels, budget)?
            }
            "$cardinality" => {
                let mut unique = BTreeSet::new();
                for value in docs.iter().filter_map(|doc| lookup(doc, field)) {
                    let key = value.to_string();
                    if key.len() > 512 {
                        return Err(LIMIT);
                    }
                    unique.insert(key);
                }
                json!({"value":unique.len()})
            }
            "$count" => {
                json!({"value":docs.iter().filter(|doc|lookup(doc,field).is_some_and(|v| !v.is_null())).count()})
            }
            _ => {
                let nums = docs
                    .iter()
                    .filter_map(|doc| {
                        lookup(doc, field)
                            .and_then(Value::as_f64)
                            .or_else(|| args["missing"].as_f64())
                    })
                    .collect::<Vec<_>>();
                metric(&nums, op, args)?
            }
        }
    }
    Ok(out)
}

fn metric(values: &[f64], op: &str, args: &Value) -> Result<Value> {
    let n = values.len();
    let sum = values.iter().sum::<f64>();
    let avg = sum / n as f64;
    let min = values.iter().copied().reduce(f64::min);
    let max = values.iter().copied().reduce(f64::max);
    Ok(match op {
        "$avg" => json!({"value":avg}),
        "$sum" => json!({"value":sum}),
        "$min" => json!({"value":min}),
        "$max" => json!({"value":max}),
        "$stats" => json!({"count":n,"sum":sum,"avg":avg,"min":min,"max":max}),
        "$extendedStats" => {
            let squares = values.iter().map(|x| x * x).sum::<f64>();
            let delta = values.iter().map(|x| (x - avg).powi(2)).sum::<f64>();
            let variance = delta / n as f64;
            let sample = delta / (n as f64 - 1.);
            let (sd, sample_sd) = (variance.sqrt(), sample.sqrt());
            let sigma = args["sigma"].as_f64().unwrap_or(2.);
            json!({"count":n,"sum":sum,"avg":avg,"min":min,"max":max,
                "sumOfSquares":squares,"variance":variance,"variancePopulation":variance,
                "varianceSampling":sample,"stdDeviation":sd,"stdDeviationPopulation":sd,
                "stdDeviationSampling":sample_sd,"stdDeviationBounds":{
                    "upper":avg+sigma*sd,"lower":avg-sigma*sd,
                    "upperPopulation":avg+sigma*sd,"lowerPopulation":avg-sigma*sd,
                    "upperSampling":avg+sigma*sample_sd,"lowerSampling":avg-sigma*sample_sd}})
        }
        "$percentiles" => {
            let mut sorted = values.to_vec();
            sorted.sort_by(f64::total_cmp);
            let defaults = json!([1, 5, 25, 50, 75, 95, 99]);
            let percentages = args
                .get("percents")
                .unwrap_or(&defaults)
                .as_array()
                .filter(|v| v.len() <= 64)
                .ok_or(INVALID)?;
            let keyed = args["keyed"].as_bool().unwrap_or(true);
            let mut result = if keyed { json!({}) } else { json!([]) };
            for p in percentages {
                let p = p
                    .as_f64()
                    .filter(|x| (0.0..=100.0).contains(x))
                    .ok_or(INVALID)?;
                let pos = p / 100. * n.saturating_sub(1) as f64;
                let v = if n == 0 {
                    Value::Null
                } else {
                    json!(
                        sorted[pos.floor() as usize] * (1. - pos.fract())
                            + sorted[pos.ceil() as usize] * pos.fract()
                    )
                };
                if keyed {
                    let key = if p.fract() == 0. {
                        format!("{p:.1}")
                    } else {
                        p.to_string()
                    };
                    result[key] = v;
                } else {
                    result
                        .as_array_mut()
                        .ok_or(INVALID)?
                        .push(json!({"key":p,"value":v}));
                }
            }
            json!({"values":result})
        }
        _ => return Err(UNSUPPORTED),
    })
}

fn facet(
    docs: &Docs,
    field: &str,
    prefix: &str,
    args: &Value,
    depth: u64,
    budget: &mut usize,
) -> Result<Value> {
    charge(budget, docs.len() + 8)?;
    let mut children: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    let base = prefix.trim_end_matches('/');
    for doc in docs {
        if let Some(segment) = lookup(doc, field)
            .and_then(Value::as_str)
            .and_then(|s| s.strip_prefix(base))
            .and_then(|s| s.strip_prefix('/'))
            .and_then(|s| s.split('/').next())
            .filter(|s| !s.is_empty())
        {
            if segment.len() > 256 {
                return Err(LIMIT);
            }
            children.entry(segment).or_default().push(doc);
        }
    }
    let mut groups = children.into_iter().collect::<Vec<_>>();
    groups.sort_by_key(|(_, v)| v.len());
    if args["order"]["count"] != "asc" {
        groups.reverse();
    }
    let mut out = vec![];
    let mut other = 0;
    for (segment, subset) in groups {
        if subset.len() < (args["minDocCount"].as_u64().unwrap_or(1) as usize)
            || out.len() >= (args["size"].as_u64().unwrap_or(10) as usize)
        {
            other += subset.len();
            continue;
        }
        let child = format!("{base}/{segment}");
        let mut node = if depth > 1 {
            facet(&subset, field, &child, args, depth - 1, budget)?
        } else {
            json!({"path":child,"sumOtherDocCount":0})
        };
        node["docCount"] = json!(subset.len());
        out.push(node);
    }
    Ok(json!({"path":prefix,"children":out,"sumOtherDocCount":other}))
}
