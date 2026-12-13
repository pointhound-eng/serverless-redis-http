use crate::resp::Reply;
use regex::{RegexSet, RegexSetBuilder, escape};
use std::fmt::Write;

/// The script reads one atomic snapshot. ARGREP filters this bounded ARSCAN
/// result in Rust so untrusted expressions never execute inside Valkey.
pub fn translate(mut args: Vec<String>) -> Vec<String> {
    if args.len() < 2 {
        return args;
    }
    if args[0].eq_ignore_ascii_case("ARGREP") {
        args[0] = "ARSCAN".into();
        args.truncate(4);
    }
    args.swap(0, 1);
    args.splice(
        ..0,
        ["EVAL".into(), include_str!("arrays.lua").into(), "1".into()],
    );
    args
}

const INVALID: &str = "invalid ARGREP arguments";

pub struct Grep {
    patterns: RegexSet,
    all: bool,
    values: bool,
    limit: usize,
}

impl Grep {
    pub fn parse(args: &[String]) -> Result<Self, &'static str> {
        let mut rest = args.get(4..).ok_or(INVALID)?.iter();
        if rest.as_slice().iter().map(String::len).sum::<usize>() > 65536 {
            return Err("ARGREP input limit");
        }
        let mut patterns = Vec::new();
        let (mut all, mut values, mut nocase, mut limit) = (false, false, false, usize::MAX);
        while let Some(option) = rest.next() {
            let option = option.to_ascii_uppercase();
            match option.as_str() {
                "AND" => all = true,
                "OR" => all = false,
                "NOCASE" => nocase = true,
                "WITHVALUES" => values = true,
                "LIMIT" => {
                    limit = rest.next().ok_or(INVALID)?.parse().map_err(|_| INVALID)?;
                    if limit == 0 {
                        return Err(INVALID);
                    }
                }
                "EXACT" | "MATCH" | "GLOB" | "RE" => {
                    let p = rest.next().ok_or(INVALID)?;
                    if patterns.len() == 250 || p.len() > 2048 {
                        return Err("ARGREP predicate limit");
                    }
                    patterns.push(match option.as_str() {
                        "EXACT" => format!(r"\A{}\z", escape(p)),
                        "MATCH" => escape(p),
                        "GLOB" => glob(p)?,
                        _ => p.clone(),
                    });
                }
                _ => return Err(INVALID),
            }
        }
        if patterns.is_empty() {
            return Err(INVALID);
        }
        let patterns = RegexSetBuilder::new(patterns)
            .case_insensitive(nocase)
            .nest_limit(64)
            .size_limit(512 << 10)
            .dfa_size_limit(128 << 10)
            .build()
            .map_err(|_| "invalid or oversized ARGREP pattern")?;
        Ok(Self {
            patterns,
            all,
            values,
            limit,
        })
    }

    pub fn convert(self, reply: Reply) -> Reply {
        let Reply::Array(rows) = reply else {
            return reply;
        };
        let mut hits = Vec::new();
        for row in rows {
            let Reply::Array(mut pair) = row else {
                return Reply::Error("ERR invalid ARSCAN row".into());
            };
            let [_, Reply::Data(bytes)] = pair.as_slice() else {
                return Reply::Error("ERR invalid ARSCAN pair".into());
            };
            let Ok(value) = std::str::from_utf8(bytes) else {
                return Reply::Error("ERR invalid array encoding".into());
            };
            let hit = if self.all {
                self.patterns.matches(value).iter().count() == self.patterns.len()
            } else {
                self.patterns.is_match(value)
            };
            if hit {
                hits.push(if self.values {
                    Reply::Array(pair)
                } else {
                    pair.swap_remove(0)
                });
                if hits.len() == self.limit {
                    break;
                }
            }
        }
        Reply::Array(hits)
    }
}

// Escape every literal as a code point, including regex character-class
// operators. Only the glob's own wildcards, negation and ranges are syntax.
pub(crate) fn glob(pattern: &str) -> Result<String, &'static str> {
    let mut output = String::from(r"(?s)\A");
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '*' => output.push_str(".*"),
            '?' => output.push('.'),
            '[' => {
                output.push('[');
                if chars.next_if(|c| matches!(c, '^' | '!')).is_some() {
                    output.push('^');
                }
                loop {
                    match chars.next().ok_or(INVALID)? {
                        ']' => break,
                        '-' => output.push('-'),
                        c => {
                            let literal = if c == '\\' {
                                chars.next().ok_or(INVALID)?
                            } else {
                                c
                            };
                            write!(output, r"\x{{{:x}}}", literal as u32).unwrap();
                        }
                    }
                }
                output.push(']');
            }
            c => {
                let literal = if c == '\\' {
                    chars.next().ok_or(INVALID)?
                } else {
                    c
                };
                write!(output, r"\x{{{:x}}}", literal as u32).unwrap();
            }
        }
    }
    output.push_str(r"\z");
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grep(kind: &str, pattern: &str) -> Result<Grep, &'static str> {
        Grep::parse(&["ARGREP", "k", "-", "+", kind, pattern].map(String::from))
    }

    #[test]
    fn glob_literals_and_ranges() {
        let pattern = grep("GLOB", r"[^a-z]\*[0-9]?\[.").unwrap().patterns;
        assert!(pattern.is_match("A*1x[."));
        assert!(!pattern.is_match("b*1x[."));
        assert!(!pattern.is_match("A*1x[.+"));
        assert!(!pattern.is_match("A*1x[a"));
        assert!(grep("GLOB", r"[\]a]").unwrap().patterns.is_match("]"));
    }

    #[test]
    fn rejects_unbounded_or_invalid_patterns() {
        for p in [r"(.)\1", r"(?=x)", "(", "a{10000000}", &"a".repeat(2049)] {
            assert!(grep("RE", p).is_err());
        }
        assert!(grep("GLOB", "[abc").is_err());
    }
}
