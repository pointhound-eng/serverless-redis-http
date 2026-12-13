//! Exact cosine ranking over a bounded set with an operator-configured embedding service.
use super::local::{LIMIT, Matcher, Row, lookup};
use super::{INVALID, Result, UNSUPPORTED};
use serde_json::{Value, json};
use url::{Host, Url};

const CONFIG: &str = "configure SRH_EMBEDDING_URL and SRH_EMBEDDING_MODEL for semantic SEARCH";
const FAILED: &str = "embedding service failed or returned invalid vectors";

// Only fields explicitly declared HYBRID can leave the gateway for embedding.
pub(super) fn validate(command: &str, filter: &Value, hybrid: impl Fn(&str) -> bool) -> Result<()> {
    let retrievers = filter
        .get("$rrf")
        .map(|rrf| {
            rrf["retrievers"]
                .as_array()
                .map(Vec::as_slice)
                .ok_or(INVALID)
        })
        .transpose()?
        .unwrap_or(std::slice::from_ref(filter));
    for retriever in retrievers {
        if let Some(ann) = retriever.get("$ann") {
            if command != "SEARCH.QUERY" || !hybrid(ann["field"].as_str().ok_or(INVALID)?) {
                return Err("semantic SEARCH requires a HYBRID field in a query");
            }
            if ann
                .get("profile")
                .is_some_and(|p| !matches!(p.as_str(), Some("fast" | "balanced" | "precise")))
            {
                return Err(INVALID);
            }
        }
    }
    Ok(())
}

fn endpoint() -> Result<Url> {
    let url =
        Url::parse(&std::env::var("SRH_EMBEDDING_URL").map_err(|_| CONFIG)?).map_err(|_| CONFIG)?;
    let local = match url.host() {
        Some(Host::Domain("localhost")) => true,
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    let allow_http =
        local || std::env::var("SRH_ALLOW_INSECURE_EMBEDDINGS").as_deref() == Ok("true");
    if !(url.scheme() == "https" || url.scheme() == "http" && allow_http)
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(CONFIG);
    }
    Ok(url)
}

async fn embeddings(inputs: &[&str]) -> Result<Vec<Vec<f64>>> {
    let url = endpoint()?;
    let model = std::env::var("SRH_EMBEDDING_MODEL").map_err(|_| CONFIG)?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(std::time::Duration::from_secs(5))
        .build()
        .map_err(|_| FAILED)?;
    let mut vectors = Vec::new();
    if inputs.iter().map(|x| x.len()).sum::<usize>() > 256 * 1024
        || inputs.iter().any(|s| s.len() > 8192)
    {
        return Err(LIMIT);
    }
    for batch in inputs.chunks(32) {
        let mut response = client
            .post(url.clone())
            .json(&json!({"model":model,"input":batch}))
            .send()
            .await
            .map_err(|_| FAILED)?;
        if !response.status().is_success() {
            return Err(FAILED);
        }
        let mut buf = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| FAILED)? {
            if buf.len() + chunk.len() > 4 * 1024 * 1024 {
                return Err(LIMIT);
            }
            buf.extend_from_slice(&chunk);
        }
        let raw: Value = serde_json::from_slice(&buf).map_err(|_| FAILED)?;
        let entries = raw["data"]
            .as_array()
            .filter(|a| a.len() == batch.len())
            .ok_or(FAILED)?;
        let mut slots = vec![None; batch.len()];
        for item in entries {
            let index = item["index"].as_u64().ok_or(FAILED)? as usize;
            let src = item["embedding"]
                .as_array()
                .filter(|a| !a.is_empty() && a.len() <= 4096)
                .ok_or(FAILED)?;
            let mut vector = src
                .iter()
                .map(|x| x.as_f64().ok_or(FAILED))
                .collect::<Result<Vec<_>>>()?;
            let norm = vector.iter().map(|x| x * x).sum::<f64>().sqrt();
            if !norm.is_finite() || norm == 0. {
                return Err(FAILED);
            }
            for x in &mut vector {
                *x /= norm;
            }
            *slots.get_mut(index).ok_or(FAILED)? = Some(vector);
        }
        for v in slots {
            vectors.push(v.ok_or(FAILED)?);
        }
    }
    Ok(vectors)
}

async fn retrieve(rows: &[Row], filter: &Value, matcher: &mut Matcher) -> Result<Vec<Option<f64>>> {
    if let Some(ann) = filter.get("$ann") {
        let field = ann["field"].as_str().ok_or(INVALID)?;
        let query = ann["query"]
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or(INVALID)?;
        let mut inputs = vec![query];
        let mut positions = vec![];
        for (index, row) in rows.iter().enumerate() {
            if let Some(condition) = ann.get("filter")
                && matcher.score(&row.doc, condition, 0, false)?.is_none()
            {
                continue;
            }
            if let Some(s) = lookup(&row.doc, field).and_then(Value::as_str) {
                positions.push(index);
                inputs.push(s);
            }
        }
        let vectors = embeddings(&inputs).await?;
        let mut scores = vec![None; rows.len()];
        for (index, vector) in positions.into_iter().zip(&vectors[1..]) {
            if vector.len() != vectors[0].len() {
                return Err(FAILED);
            }
            let dot = vector
                .iter()
                .zip(&vectors[0])
                .map(|(a, b)| a * b)
                .sum::<f64>();
            scores[index] = Some(((dot + 1.) / 2.).clamp(0., 1.));
        }
        return Ok(scores);
    }
    let filter = filter
        .get("$standard")
        .map(|v| &v["query"])
        .unwrap_or(filter);
    rows.iter()
        .map(|row| matcher.score(&row.doc, filter, 0, false))
        .collect()
}

pub(super) async fn rank(
    rows: &[Row],
    filter: &Value,
    matcher: &mut Matcher,
    limit: usize,
) -> Result<Vec<Option<f64>>> {
    let Some(rrf) = filter.get("$rrf") else {
        return retrieve(rows, filter, matcher).await;
    };
    let constant = rrf["rankConstant"].as_f64().unwrap_or(60.);
    let window = rrf["window"].as_u64().unwrap_or(limit as u64) as usize;
    let retrievers = rrf["retrievers"].as_array().ok_or(INVALID)?;
    if !(2..=10).contains(&retrievers.len()) || !(1..=1000).contains(&window) || constant < 0. {
        return Err(INVALID);
    }
    let mut scores = vec![None; rows.len()];
    for retriever in retrievers {
        if retriever.get("$rrf").is_some() {
            return Err(UNSUPPORTED);
        }
        let weight = retriever["$standard"]["weight"]
            .as_f64()
            .or_else(|| retriever["$ann"]["weight"].as_f64())
            .unwrap_or(1.);
        if !weight.is_finite() || weight < 0. {
            return Err(INVALID);
        }
        let mut ranked = retrieve(rows, retriever, matcher)
            .await?
            .into_iter()
            .enumerate()
            .filter_map(|(index, s)| s.map(|s| (index, s)))
            .collect::<Vec<_>>();
        ranked.sort_by(|a, b| b.1.total_cmp(&a.1));
        for (position, (index, _)) in ranked.iter().take(window).enumerate() {
            *scores[*index].get_or_insert(0.) += weight / (constant + 1. + position as f64);
        }
    }
    Ok(scores)
}
