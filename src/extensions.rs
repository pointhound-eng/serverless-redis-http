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

pub fn vector(mut args: Vec<String>) -> Result<Vec<String>, &'static str> {
    let bad = "invalid vector arguments";
    args[0].make_ascii_uppercase();
    let start = match args[0].as_str() {
        "VECTOR.CREATE"
            if (args.len() == 6 || (args.len() == 7 && args[6] == "EXISTSOK"))
                && args[2] == "DIM"
                && args[4] == "METRIC" =>
        {
            None
        }
        "VECTOR.GET" | "VECTOR.DEL" if args.len() == 3 => None,
        "VECTOR.COUNT" | "VECTOR.INFO" | "VECTOR.DROP" if args.len() == 2 => None,
        "VECTOR.ADD" if args.len() >= 5 => Some(3),
        "VECTOR.QUERY" if args.len() >= 6 && args[2] == "TOPK" => {
            if args[4] == "PROFILE" {
                if !matches!(
                    args[5].to_ascii_uppercase().as_str(),
                    "FAST" | "PRECISE" | "BALANCED"
                ) {
                    return Err(bad);
                }
                Some(6)
            } else {
                Some(4)
            }
        }
        _ => return Err(bad),
    };
    if args[1].len() > 1024 || args.get(2).is_some_and(|s| s.len() > 1024) {
        return Err(bad);
    }
    if let Some(i) = start
        && args.get(i).is_some_and(|s| s == "BASE64-FP32")
    {
        if args.len() != i + 2 {
            return Err(bad);
        }
        let data = STANDARD.decode(&args[i + 1]).map_err(|_| bad)?;
        if !data.len().is_multiple_of(4) || data.len() > 4096 * 4 {
            return Err(bad);
        }
        args.truncate(i);
        args.extend(["VALUES".into(), (data.len() / 4).to_string()]);
        args.extend(
            data.as_chunks::<4>()
                .0
                .iter()
                .map(|b| f32::from_le_bytes(*b).to_string()),
        );
    }
    let key = args.remove(1);
    args.splice(
        ..0,
        [
            "EVAL".into(),
            include_str!("vector.lua").into(),
            "1".into(),
            key,
        ],
    );
    Ok(args)
}
