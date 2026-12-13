use base64::{Engine, engine::general_purpose::STANDARD};

const SCAN: &str = r#"
local page = redis.call('SCAN', unpack(ARGV))
local result = {}
for i,key in ipairs(page[2]) do
  result[2*i-1] = key
  result[2*i] = redis.call('TYPE',key).ok
end
return {page[1],result}
"#;

pub fn scan(mut args: Vec<String>) -> Result<Vec<String>, &'static str> {
    args.pop();
    if args.len() > 6 || !args.len().is_multiple_of(2) {
        return Err("invalid typed scan");
    }
    for pair in args[2..].as_chunks::<2>().0 {
        if !(pair[0].eq_ignore_ascii_case("match")
            || (pair[0].eq_ignore_ascii_case("count")
                && matches!(pair[1].parse::<usize>(), Ok(1..=10000))))
        {
            return Err("invalid typed scan option");
        }
    }
    args.splice(..1, ["EVAL_RO".into(), SCAN.into(), "0".into()]);
    Ok(args)
}

pub fn vector(args: Vec<String>) -> Result<Vec<String>, &'static str> {
    const BAD: &str = "invalid vector arguments";
    const MAX_DIM: usize = 32768;
    let mut fields = args.into_iter();
    let cmd = fields.next().ok_or(BAD)?.to_ascii_uppercase();
    let key = fields.next().filter(|s| s.len() <= 1024).ok_or(BAD)?;
    let read_only = matches!(
        cmd.as_str(),
        "VECTOR.INFO" | "VECTOR.COUNT" | "VECTOR.GET" | "VECTOR.QUERY"
    );
    let mut wire = vec![
        if read_only { "EVAL_RO" } else { "EVAL" }.into(),
        include_str!("vector.lua").into(),
        "1".into(),
        key,
        cmd.clone(),
    ];
    match cmd.as_str() {
        "VECTOR.GET" | "VECTOR.DEL" | "VECTOR.ADD" => {
            wire.push(fields.next().filter(|s| s.len() <= 1024).ok_or(BAD)?);
        }
        "VECTOR.QUERY" => (),
        "VECTOR.COUNT" | "VECTOR.INFO" | "VECTOR.DROP" if fields.len() == 0 => return Ok(wire),
        "VECTOR.CREATE" => {
            let mut dim = None;
            let mut metric = None;
            let mut exists_ok = false;
            while let Some(option) = fields.next() {
                match option.to_ascii_uppercase().as_str() {
                    "DIM" if dim.is_none() => {
                        dim = Some(
                            fields
                                .next()
                                .filter(|d| matches!(d.parse::<usize>(), Ok(1..=MAX_DIM)))
                                .ok_or(BAD)?,
                        );
                    }
                    "METRIC" if metric.is_none() => {
                        metric = Some(fields.next().ok_or(BAD)?.to_ascii_uppercase());
                    }
                    "EXISTSOK" if !exists_ok => exists_ok = true,
                    _ => return Err(BAD),
                }
            }
            wire.extend([dim.ok_or(BAD)?, metric.ok_or(BAD)?, exists_ok.to_string()]);
            return Ok(wire);
        }
        _ => return Err(BAD),
    }
    if cmd != "VECTOR.ADD" && cmd != "VECTOR.QUERY" {
        return if fields.len() == 0 {
            Ok(wire)
        } else {
            Err(BAD)
        };
    }

    // Accept both the SDK's PROFILE-before-vector order and the documented trailing form.
    let query = cmd == "VECTOR.QUERY";
    let mut top_k = None;
    let mut profile = false;
    let mut values = None;
    while let Some(option) = fields.next() {
        match option.to_ascii_uppercase().as_str() {
            "TOPK" if query && top_k.is_none() => {
                top_k = Some(
                    fields
                        .next()
                        .filter(|s| matches!(s.parse::<usize>(), Ok(1..=1000)))
                        .ok_or(BAD)?,
                );
            }
            "PROFILE" if query && !profile => {
                if !matches!(
                    fields.next().ok_or(BAD)?.to_ascii_uppercase().as_str(),
                    "FAST" | "PRECISE" | "BALANCED"
                ) {
                    return Err(BAD);
                }
                profile = true;
            }
            "VALUES" if values.is_none() => {
                let n = fields
                    .next()
                    .ok_or(BAD)?
                    .parse::<usize>()
                    .map_err(|_| BAD)?;
                if !(1..=MAX_DIM).contains(&n) || n > fields.len() {
                    return Err(BAD);
                }
                values = Some(fields.by_ref().take(n).collect::<Vec<_>>());
            }
            kind @ ("BASE64-FP32" | "FP32") if values.is_none() => {
                let blob = fields.next().ok_or(BAD)?;
                let data = if kind == "FP32" {
                    blob.into_bytes()
                } else {
                    STANDARD.decode(blob).map_err(|_| BAD)?
                };
                if data.is_empty() || !data.len().is_multiple_of(4) || data.len() > MAX_DIM * 4 {
                    return Err(BAD);
                }
                values = Some(
                    data.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|b| format!("{:.8e}", f32::from_le_bytes(*b)))
                        .collect(),
                );
            }
            _ => return Err(BAD),
        }
    }
    if query {
        wire.push(top_k.ok_or(BAD)?);
    }
    wire.extend(values.ok_or(BAD)?);
    Ok(wire)
}
