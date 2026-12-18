use super::Query;
use crate::error::{AppError, Result};
use memchr::memmem::Finder;
use std::{ops::ControlFlow, sync::Arc};

#[derive(Clone)]
pub(super) struct Matcher {
    kind: Kind,
    whole_word: bool,
    whole_file: bool,
    prefilter: Option<Prefilter>,
}

#[derive(Clone)]
enum Kind {
    Literal(Arc<Finder<'static>>),
    Regex(regex::Regex),
    Pcre2(Pcre2Matcher),
}

#[derive(Clone)]
enum Prefilter {
    Literal(Arc<Finder<'static>>),
    Regex(regex::Regex),
}

impl Prefilter {
    fn is_match(&self, text: &str) -> bool {
        match self {
            Self::Literal(finder) => finder.find(text.as_bytes()).is_some(),
            Self::Regex(regex) => regex.is_match(text),
        }
    }
}

#[derive(Clone)]
struct Pcre2Matcher {
    pattern: String,
    case_sensitive: bool,
    regex: pcre2::bytes::Regex,
}

impl Pcre2Matcher {
    const MAX_JIT_STACK_BYTES: usize = 1024 * 1024;
    // PCRE2 error codes for catastrophic backtracking / recursion limits.
    const PCRE2_ERROR_MATCHLIMIT: i32 = -47;
    const PCRE2_ERROR_DEPTHLIMIT: i32 = -53;

    fn build(pattern: &str, case_sensitive: bool, jit: bool) -> Result<pcre2::bytes::Regex> {
        let mut builder = pcre2::bytes::RegexBuilder::new();
        builder
            .utf(true)
            .ucp(true)
            .multi_line(true)
            .caseless(!case_sensitive)
            .jit_if_available(jit);
        if jit {
            builder.max_jit_stack_size(Some(Self::MAX_JIT_STACK_BYTES));
        }
        builder
            .build(pattern)
            .map_err(|e| AppError::new("regex", e.to_string()))
    }

    #[cfg(test)]
    fn new(pattern: String, case_sensitive: bool) -> Result<Self> {
        let regex = Self::build(&pattern, case_sensitive, true)?;
        Ok(Self {
            pattern,
            case_sensitive,
            regex,
        })
    }

    fn find_all(
        &self,
        text: &str,
        mut f: impl FnMut(usize, usize) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>> {
        match self.run_iter(&self.regex, text, &mut f) {
            Ok(flow) => Ok(flow),
            Err(error)
                if matches!(
                    error.code(),
                    Self::PCRE2_ERROR_MATCHLIMIT | Self::PCRE2_ERROR_DEPTHLIMIT
                ) =>
            {
                Err(AppError::new("regex", error.to_string()))
            }
            // JIT has a bounded stack; fall back to the interpreter so valid
            // patterns never fail differently from replacement planning.
            Err(_) => {
                let fallback = Self::build(&self.pattern, self.case_sensitive, false)?;
                self.run_iter(&fallback, text, &mut f)
                    .map_err(|e| AppError::new("regex", e.to_string()))
            }
        }
    }

    fn run_iter(
        &self,
        regex: &pcre2::bytes::Regex,
        text: &str,
        f: &mut impl FnMut(usize, usize) -> ControlFlow<()>,
    ) -> std::result::Result<ControlFlow<()>, pcre2::Error> {
        for found in regex.find_iter(text.as_bytes()) {
            let m = found?;
            if f(m.start(), m.end()).is_break() {
                return Ok(ControlFlow::Break(()));
            }
        }
        Ok(ControlFlow::Continue(()))
    }
}

impl Matcher {
    pub(super) fn new(query: &Query) -> Result<Self> {
        let whole_file = needs_whole_file(query);
        if !query.regex && query.case_sensitive && !whole_file {
            return Ok(Self {
                kind: Kind::Literal(Arc::new(Finder::new(query.text.as_bytes()).into_owned())),
                whole_word: query.whole_word,
                whole_file: false,
                prefilter: None,
            });
        }

        if !query.regex && !whole_file {
            let escaped = regex::escape(&query.text);
            if let Ok(regex) = regex::RegexBuilder::new(&escaped)
                .case_insensitive(!query.case_sensitive)
                .build()
            {
                return Ok(Self {
                    kind: Kind::Regex(regex),
                    whole_word: query.whole_word,
                    whole_file: false,
                    prefilter: None,
                });
            }
        }

        let pcre_pattern = crate::replacement::pattern(query);
        // Validate regex syntax with PCRE2 up front so invalid patterns always
        // fail with `"regex"` even when the workspace contains no matching files.
        if query.regex {
            Pcre2Matcher::build(&pcre_pattern, query.case_sensitive, false)?;
        }

        if !whole_file
            && query.regex
            && !query.whole_word
            && let Ok(regex) = regex::RegexBuilder::new(&query.text)
                .case_insensitive(!query.case_sensitive)
                .multi_line(true)
                .build()
        {
            return Ok(Self {
                kind: Kind::Regex(regex),
                whole_word: false,
                whole_file: false,
                prefilter: None,
            });
        }

        let pcre_regex = Pcre2Matcher::build(&pcre_pattern, query.case_sensitive, true)?;
        let prefilter = build_multiline_prefilter(query);
        Ok(Self {
            kind: Kind::Pcre2(Pcre2Matcher {
                pattern: pcre_pattern,
                case_sensitive: query.case_sensitive,
                regex: pcre_regex,
            }),
            whole_word: false,
            whole_file: true,
            prefilter,
        })
    }

    pub(super) fn needs_whole_file(&self) -> bool {
        self.whole_file
    }

    pub(super) fn can_block_find(&self) -> bool {
        matches!(self.kind, Kind::Literal(_) | Kind::Regex(_))
    }

    pub(super) fn block_find(&self, text: &str, from: usize) -> Option<usize> {
        match &self.kind {
            Kind::Literal(finder) => finder.find(&text.as_bytes()[from..]).map(|at| from + at),
            Kind::Regex(regex) => regex.find_at(text, from).map(|m| m.start()),
            Kind::Pcre2(_) => None,
        }
    }

    pub(super) fn prefilter_accepts(&self, text: &str) -> bool {
        self.prefilter
            .as_ref()
            .is_none_or(|prefilter| prefilter.is_match(text))
    }

    pub(super) fn find_all(
        &self,
        text: &str,
        mut f: impl FnMut(usize, usize) -> ControlFlow<()>,
    ) -> Result<ControlFlow<()>> {
        match &self.kind {
            Kind::Literal(finder) => {
                let bytes = text.as_bytes();
                let needle_len = finder.needle().len();
                let mut pos = 0;
                while pos <= bytes.len() {
                    let Some(offset) = finder.find(&bytes[pos..]) else {
                        break;
                    };
                    let start = pos + offset;
                    let end = start + needle_len;
                    if self.whole_word && !is_whole_word(bytes, start, end) {
                        pos = start + char_width(bytes, start);
                        continue;
                    }
                    if f(start, end).is_break() {
                        return Ok(ControlFlow::Break(()));
                    }
                    pos = if end > start {
                        end
                    } else {
                        start + char_width(bytes, start)
                    };
                }
                Ok(ControlFlow::Continue(()))
            }
            Kind::Regex(regex) => {
                let bytes = text.as_bytes();
                if !self.whole_word {
                    for m in regex.find_iter(text) {
                        if f(m.start(), m.end()).is_break() {
                            return Ok(ControlFlow::Break(()));
                        }
                    }
                    return Ok(ControlFlow::Continue(()));
                }
                let mut pos = 0;
                while pos <= bytes.len() {
                    let Some(m) = regex.find_at(text, pos) else {
                        break;
                    };
                    let (start, end) = (m.start(), m.end());
                    if !is_whole_word(bytes, start, end) {
                        pos = start + char_width(bytes, start);
                        continue;
                    }
                    if f(start, end).is_break() {
                        return Ok(ControlFlow::Break(()));
                    }
                    pos = if end > start {
                        end
                    } else {
                        start + char_width(bytes, start)
                    };
                }
                Ok(ControlFlow::Continue(()))
            }
            Kind::Pcre2(pcre) => pcre.find_all(text, f),
        }
    }
}

fn needs_whole_file(query: &Query) -> bool {
    if query.text.contains(['\n', '\r']) {
        return true;
    }
    if !query.regex {
        return false;
    }
    let text = query.text.as_str();
    if text.contains("[^") || text.contains("(?") {
        return true;
    }
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\'
            && matches!(
                chars.next(),
                Some(
                    'n' | 'r'
                        | 's'
                        | 'W'
                        | 'D'
                        | 'R'
                        | 'v'
                        | 'x'
                        | 'u'
                        | 'o'
                        | '0'
                        | 'A'
                        | 'z'
                        | 'Z'
                        | 'G'
                        | 'K'
                        | 'p'
                        | 'P'
                        | 'Q'
                        | '1'..='9',
                )
            )
        {
            return true;
        }
    }
    false
}

fn build_multiline_prefilter(query: &Query) -> Option<Prefilter> {
    if query.regex {
        return None;
    }
    let normalized = query.text.replace("\r\n", "\n");
    let anchor = normalized
        .split('\n')
        .filter(|line| !line.is_empty())
        .max_by_key(|line| line.len())?;
    if query.case_sensitive {
        Some(Prefilter::Literal(Arc::new(
            Finder::new(anchor.as_bytes()).into_owned(),
        )))
    } else {
        regex::RegexBuilder::new(&regex::escape(anchor))
            .case_insensitive(true)
            .build()
            .ok()
            .map(Prefilter::Regex)
    }
}

fn char_width(bytes: &[u8], i: usize) -> usize {
    match bytes.get(i) {
        Some(0xF0..) => 4,
        Some(0xE0..) => 3,
        Some(0xC0..) => 2,
        _ => 1,
    }
}

fn char_before(bytes: &[u8], i: usize) -> Option<char> {
    let start = bytes[..i].iter().rposition(|&b| (b as i8) >= -0x40)?;
    std::str::from_utf8(&bytes[start..i]).ok()?.chars().next()
}

fn char_after(bytes: &[u8], i: usize) -> Option<char> {
    let end = (i + char_width(bytes, i)).min(bytes.len());
    std::str::from_utf8(bytes.get(i..end)?).ok()?.chars().next()
}

// Match PCRE2 UCP `\w` semantics (`(?<!\w)...(?!\w)` in `replacement::pattern`).
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn is_whole_word(bytes: &[u8], start: usize, end: usize) -> bool {
    !char_before(bytes, start).is_some_and(is_word_char)
        && !char_after(bytes, end).is_some_and(is_word_char)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_query(text: &str) -> Query {
        Query {
            text: text.into(),
            case_sensitive: true,
            whole_word: false,
            regex: false,
            include: String::new(),
            exclude: String::new(),
            use_ignore: true,
            open_only: false,
            changed_only: false,
            follow_symlinks: false,
            encoding: None,
            context: 0,
        }
    }

    fn collect(matcher: &Matcher, text: &str) -> Vec<(usize, usize)> {
        let mut out = vec![];
        let _ = matcher
            .find_all(text, |s, e| {
                out.push((s, e));
                ControlFlow::Continue(())
            })
            .unwrap();
        out
    }

    #[test]
    fn tiered_matcher_agrees_with_pcre2_across_modes() {
        let cases = [
            (make_query("foo"), "foo bar foo_baz _foo foo"),
            (
                Query {
                    whole_word: true,
                    ..make_query("foo")
                },
                "foo bar foo_baz _foo 中文foo foo2 foo",
            ),
            (
                Query {
                    case_sensitive: false,
                    whole_word: true,
                    ..make_query("Foo")
                },
                "FOO foo_bar xFoo foo!",
            ),
            (
                Query {
                    whole_word: true,
                    ..make_query("->")
                },
                "a->b -> x-> ->y",
            ),
            (
                Query {
                    regex: true,
                    ..make_query("foo[0-9]+")
                },
                "foo foo1 foo23 bar",
            ),
            (
                Query {
                    regex: true,
                    ..make_query("(?<=@)user")
                },
                "user @user xuser",
            ),
            (make_query("line1\nline2"), "line1\r\nline2\nline1\nline2"),
        ];

        for (query, subject) in cases {
            let matcher = Matcher::new(&query).unwrap();
            let actual = collect(&matcher, subject);
            let pcre = Pcre2Matcher::new(crate::replacement::pattern(&query), query.case_sensitive)
                .unwrap();
            let mut expected = vec![];
            let _ = pcre
                .find_all(subject, |s, e| {
                    expected.push((s, e));
                    ControlFlow::Continue(())
                })
                .unwrap();
            assert_eq!(actual, expected, "query: {:?}", query.text);
        }
    }

    #[test]
    fn literal_and_single_line_regex_use_fast_tiers() {
        let literal = Matcher::new(&make_query("needle")).unwrap();
        assert!(!literal.needs_whole_file());
        assert!(literal.can_block_find());

        let ci = Matcher::new(&Query {
            case_sensitive: false,
            whole_word: true,
            ..make_query("needle")
        })
        .unwrap();
        assert!(!ci.needs_whole_file());
        assert!(ci.can_block_find());

        let lookbehind = Matcher::new(&Query {
            regex: true,
            ..make_query("(?<=a)b")
        })
        .unwrap();
        assert!(lookbehind.needs_whole_file());
        assert!(!lookbehind.can_block_find());
    }
}
