//! Rule files in gitleaks' format, and the compiled rules the scanner runs.
//!
//! The format is gitleaks v8's, so an existing `gitleaks.toml` or a rule
//! someone found online drops straight in. What gitleaks does with a file in a
//! repository (paths, commits) has no meaning for a transcript, so a rule that
//! matches on a path alone is skipped and an allowlist that only names paths or
//! commits never allows anything. OmniMem adds `blockAt` (see
//! `rules/builtin.toml`) and reads `pii:<class>` tags; gitleaks ignores both.

use regex::{Regex, RegexBuilder};
use serde::Deserialize;

use crate::Error;

/// Compiled regexes can be large (gitleaks' generic rules are); the regex
/// crate's default 10 MB cap refuses some of them.
const REGEX_SIZE_LIMIT: usize = 1 << 26;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RuleFile {
    #[serde(default)]
    pub rules: Vec<RawRule>,
    /// gitleaks before 8.21: one global allowlist.
    #[serde(default)]
    pub allowlist: Option<RawAllowlist>,
    /// gitleaks 8.21 and later: several.
    #[serde(default)]
    pub allowlists: Vec<RawAllowlist>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawRule {
    pub id: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub regex: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub secret_group: Option<usize>,
    #[serde(default)]
    pub entropy: Option<f64>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub allowlist: Option<RawAllowlist>,
    #[serde(default)]
    pub allowlists: Vec<RawAllowlist>,
    /// OmniMem's own: this many hits in one segment drop the segment.
    #[serde(default)]
    pub block_at: Option<usize>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawAllowlist {
    #[serde(default)]
    pub condition: Option<String>,
    #[serde(default)]
    pub regex_target: Option<String>,
    #[serde(default)]
    pub regexes: Vec<String>,
    #[serde(default)]
    pub stopwords: Vec<String>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub commits: Vec<String>,
}

/// What an allowlist regex is matched against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Target {
    Secret,
    Match,
    Line,
}

#[derive(Debug, Clone)]
pub(crate) struct Allowlist {
    all: bool,
    target: Target,
    regexes: Vec<Regex>,
    stopwords: Vec<String>,
    /// Paths or commits were given: conditions a transcript can never meet.
    unmeetable: bool,
}

impl Allowlist {
    fn compile(raw: RawAllowlist, file: &str, rule: &str) -> Result<Self, Error> {
        let all = raw
            .condition
            .as_deref()
            .is_some_and(|c| c.eq_ignore_ascii_case("and"));
        let target = match raw.regex_target.as_deref() {
            Some("match") => Target::Match,
            Some("line") => Target::Line,
            _ => Target::Secret,
        };
        let regexes = raw
            .regexes
            .iter()
            .map(|r| compile(r, file, rule))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            all,
            target,
            regexes,
            stopwords: raw.stopwords.iter().map(|s| s.to_lowercase()).collect(),
            unmeetable: !raw.paths.is_empty() || !raw.commits.is_empty(),
        })
    }

    /// An entry a person added on its own, outside any rule file.
    pub(crate) fn from_entry(entry: &crate::Allow) -> Result<Self, Error> {
        let mut list = Self {
            all: false,
            target: Target::Secret,
            regexes: Vec::new(),
            stopwords: Vec::new(),
            unmeetable: false,
        };
        match entry {
            crate::Allow::Regex(pattern) => {
                list.regexes
                    .push(compile(pattern, "allowlist", "(allowlist)")?)
            }
            crate::Allow::Stopword(word) => list.stopwords.push(word.to_lowercase()),
        }
        Ok(list)
    }

    /// Whether this allowlist lets a finding through.
    pub(crate) fn allows(&self, secret: &str, whole: &str, line: &str) -> bool {
        let target = match self.target {
            Target::Secret => secret,
            Target::Match => whole,
            Target::Line => line,
        };
        let lower = secret.to_lowercase();
        let regex_hit =
            (!self.regexes.is_empty()).then(|| self.regexes.iter().any(|r| r.is_match(target)));
        let stop_hit = (!self.stopwords.is_empty())
            .then(|| self.stopwords.iter().any(|w| lower.contains(w.as_str())));
        let checks = [regex_hit, stop_hit];
        if self.all {
            // Every condition given must hold, and paths or commits never do.
            !self.unmeetable
                && checks.iter().flatten().count() > 0
                && checks.iter().flatten().all(|&c| c)
        } else {
            checks.iter().flatten().any(|&c| c)
        }
    }
}

/// One rule, ready to run.
#[derive(Debug)]
pub(crate) struct Rule {
    pub id: String,
    pub description: String,
    pub regex: Regex,
    pub source: String,
    pub secret_group: Option<usize>,
    pub entropy: Option<f64>,
    pub keywords: Vec<String>,
    pub pii: Option<String>,
    pub allowlists: Vec<Allowlist>,
    pub block_at: Option<usize>,
}

/// A parsed file: its rules and its global allowlists.
pub(crate) struct Compiled {
    pub rules: Vec<Rule>,
    pub allowlists: Vec<Allowlist>,
    pub skipped: usize,
}

pub(crate) fn parse(text: &str, file: &str) -> Result<Compiled, Error> {
    let raw: RuleFile = toml::from_str(text).map_err(|source| Error::Toml {
        file: file.to_owned(),
        message: source.message().to_owned(),
    })?;
    let mut rules = Vec::with_capacity(raw.rules.len());
    let mut skipped = 0;
    for rule in raw.rules {
        let Some(pattern) = rule.regex.as_deref() else {
            // A path-only rule finds files, and a transcript is not a file.
            if rule.path.is_some() {
                skipped += 1;
                continue;
            }
            return Err(Error::MissingRegex {
                file: file.to_owned(),
                rule: rule.id,
            });
        };
        if rule.id.trim().is_empty() {
            return Err(Error::MissingId {
                file: file.to_owned(),
            });
        }
        let regex = compile(pattern, file, &rule.id)?;
        if let Some(group) = rule.secret_group
            && group >= regex.captures_len()
        {
            return Err(Error::SecretGroup {
                file: file.to_owned(),
                rule: rule.id,
                group,
            });
        }
        let mut allowlists = Vec::new();
        for list in rule.allowlist.into_iter().chain(rule.allowlists) {
            allowlists.push(Allowlist::compile(list, file, &rule.id)?);
        }
        let pii = rule
            .tags
            .iter()
            .find_map(|t| t.strip_prefix("pii:"))
            .map(str::to_owned);
        // The id goes into placeholders, so it is kept to what one may hold.
        let id: String = rule
            .id
            .trim()
            .to_lowercase()
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "-_.".contains(c) {
                    c
                } else {
                    '-'
                }
            })
            .collect();
        if id.len() > 64 {
            return Err(Error::LongId {
                file: file.to_owned(),
                rule: id,
            });
        }
        rules.push(Rule {
            id,
            description: rule.description,
            source: pattern.to_owned(),
            regex,
            secret_group: rule.secret_group.filter(|&g| g > 0),
            entropy: rule.entropy.filter(|&e| e > 0.0),
            keywords: rule.keywords.iter().map(|k| k.to_lowercase()).collect(),
            pii,
            allowlists,
            block_at: rule.block_at.filter(|&n| n > 0),
        });
    }
    let mut allowlists = Vec::new();
    for list in raw.allowlist.into_iter().chain(raw.allowlists) {
        allowlists.push(Allowlist::compile(list, file, "(global)")?);
    }
    Ok(Compiled {
        rules,
        allowlists,
        skipped,
    })
}

pub(crate) fn compile(pattern: &str, file: &str, rule: &str) -> Result<Regex, Error> {
    RegexBuilder::new(&from_go(pattern))
        .size_limit(REGEX_SIZE_LIMIT)
        .dfa_size_limit(REGEX_SIZE_LIMIT)
        .build()
        .map_err(|source| Error::Regex {
            file: file.to_owned(),
            rule: rule.to_owned(),
            message: source.to_string(),
        })
}

/// A pattern in Go's dialect, as gitleaks rules are written, in Rust's.
///
/// The two are the same RE2 syntax but for one habit: Go reads a `{` or `}`
/// that isn't part of a repetition (`{3}`, `{3,}`, `{3,8}`) as the character,
/// where Rust refuses the pattern. Those are escaped here; everything else
/// passes through untouched, so a pattern already valid in Rust is unchanged.
pub(crate) fn from_go(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::with_capacity(pattern.len() + 8);
    let mut in_class = false;
    // Whether there is something before this point for a repetition to repeat.
    let mut repeatable = false;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' => {
                out.push(c);
                if let Some(&next) = chars.get(i + 1) {
                    out.push(next);
                    i += 1;
                }
                repeatable = true;
            }
            '[' if !in_class => {
                in_class = true;
                out.push(c);
                // A `]` straight after `[` or `[^` is a literal member.
                if chars.get(i + 1) == Some(&'^') {
                    out.push('^');
                    i += 1;
                }
                if chars.get(i + 1) == Some(&']') {
                    out.push(']');
                    i += 1;
                }
            }
            ']' if in_class => {
                in_class = false;
                out.push(c);
                repeatable = true;
            }
            _ if in_class => out.push(c),
            '{' => {
                let end = quantifier_end(&chars, i).filter(|_| repeatable);
                match end {
                    Some(end) => {
                        out.extend(&chars[i..=end]);
                        i = end;
                    }
                    None => out.push_str("\\{"),
                }
                repeatable = true;
            }
            '}' => {
                out.push_str("\\}");
                repeatable = true;
            }
            '(' | '|' => {
                out.push(c);
                repeatable = false;
            }
            _ => {
                out.push(c);
                repeatable = true;
            }
        }
        i += 1;
    }
    out
}

/// The index of the `}` closing a repetition that opens at `chars[open]`.
fn quantifier_end(chars: &[char], open: usize) -> Option<usize> {
    let mut i = open + 1;
    let digits = |i: &mut usize| {
        let start = *i;
        while chars.get(*i).is_some_and(char::is_ascii_digit) {
            *i += 1;
        }
        *i > start
    };
    if !digits(&mut i) {
        return None;
    }
    if chars.get(i) == Some(&',') {
        i += 1;
        digits(&mut i);
    }
    (chars.get(i) == Some(&'}')).then_some(i)
}

/// Shannon entropy in bits per character, as gitleaks measures it.
pub(crate) fn shannon_entropy(text: &str) -> f64 {
    // In character order, so the sum is the same sum every time and on
    // every build: a hash map's order would move its last bit about.
    let mut counts = std::collections::BTreeMap::<char, usize>::new();
    let mut total = 0usize;
    for c in text.chars() {
        *counts.entry(c).or_default() += 1;
        total += 1;
    }
    if total == 0 {
        return 0.0;
    }
    let n = total as f64;
    counts
        .values()
        .map(|&c| {
            let p = c as f64 / n;
            -p * p.log2()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entropy_tells_a_key_from_a_word() {
        assert!(shannon_entropy("aaaaaaaa") < 0.01);
        assert!(shannon_entropy("password") < 3.0);
        assert!(shannon_entropy("q8Zr2LkP0vXa9TbN") > 3.5);
    }

    #[test]
    fn go_braces_become_literal_and_repetitions_stay() {
        assert_eq!(from_go(r"a{3,8}b{2}c{4,}"), r"a{3,8}b{2}c{4,}");
        assert_eq!(from_go(r"\$?{{[^}]+}}"), r"\$?\{\{[^}]+\}\}");
        assert_eq!(from_go(r"[{}]{2}"), r"[{}]{2}");
        assert_eq!(from_go(r"x\{y\}"), r"x\{y\}");
        assert_eq!(from_go(r"({1})"), r"(\{1\})");
        assert_eq!(from_go(r"a{,3}"), r"a\{,3\}");
        assert!(Regex::new(&from_go(r"['\x22]?\$?{{[^}]+}}")).is_ok());
    }

    #[test]
    fn a_path_only_rule_is_skipped_not_refused() {
        let compiled = parse(
            "[[rules]]\nid = \"pkcs12-file\"\npath = '''\\.p12$'''\n",
            "test.toml",
        )
        .unwrap();
        assert!(compiled.rules.is_empty());
        assert_eq!(compiled.skipped, 1);
    }

    #[test]
    fn a_rule_without_a_regex_or_path_is_refused() {
        assert!(matches!(
            parse("[[rules]]\nid = \"broken\"\n", "test.toml"),
            Err(Error::MissingRegex { .. })
        ));
    }

    #[test]
    fn a_bad_regex_names_the_rule() {
        let Err(Error::Regex { rule, .. }) = parse(
            "[[rules]]\nid = \"bad\"\nregex = '''(unclosed'''\n",
            "t.toml",
        ) else {
            panic!("expected a regex error");
        };
        assert_eq!(rule, "bad");
    }

    #[test]
    fn an_allowlist_of_paths_alone_never_allows() {
        let list = Allowlist::compile(
            RawAllowlist {
                paths: vec!["vendor/".into()],
                ..RawAllowlist::default()
            },
            "t",
            "r",
        )
        .unwrap();
        assert!(!list.allows("secret", "secret", "secret"));
    }
}
