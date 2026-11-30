use crate::{check_cancel, Hit, View};
use memchr::{memchr2, memmem::Finder};
use rayon::prelude::*;
use regex::{Regex, RegexBuilder};
use rs_protocol::*;
use std::{
    cmp::Ordering,
    collections::HashMap,
    sync::{atomic::AtomicBool, Arc},
};
use unicode_casefold::{Locale, UnicodeCaseFold, Variant};

fn fold(s: &str) -> String {
    s.case_fold_with(Variant::Simple, Locale::NonTurkic)
        .collect()
}
fn extension(s: &str) -> &str {
    s.rsplit_once('.')
        .filter(|(base, _)| !base.is_empty())
        .map_or("", |(_, ext)| ext)
}
fn inside<T: Ord>(v: &T, r: &HalfOpen<T>) -> bool {
    r.start_inclusive.as_ref().is_none_or(|lo| v >= lo)
        && r.end_exclusive.as_ref().is_none_or(|hi| v < hi)
}

struct AsciiFoldMatcher {
    needle_lower: Vec<u8>,
    first_lo: u8,
    first_hi: u8,
    unicode_fallback: Option<Box<Regex>>,
}

impl AsciiFoldMatcher {
    fn new(pattern: &str, fallback: Option<Regex>) -> Self {
        let needle_lower: Vec<u8> = pattern.bytes().map(|b| b.to_ascii_lowercase()).collect();
        let first_lo = needle_lower[0];
        let first_hi = first_lo.to_ascii_uppercase();
        Self {
            needle_lower,
            first_lo,
            first_hi,
            unicode_fallback: fallback.map(Box::new),
        }
    }

    fn find_from(&self, hay: &[u8], mut offset: usize) -> Option<usize> {
        let nlen = self.needle_lower.len();
        while offset + nlen <= hay.len() {
            let rel = memchr2(self.first_lo, self.first_hi, &hay[offset..])?;
            let pos = offset + rel;
            if pos + nlen > hay.len() {
                return None;
            }
            if hay[pos..pos + nlen].eq_ignore_ascii_case(&self.needle_lower) {
                return Some(pos);
            }
            offset = pos + 1;
        }
        None
    }

    fn is_match(&self, target: &str) -> bool {
        match self.unicode_fallback.as_deref() {
            Some(re) if !target.is_ascii() => re.is_match(target),
            _ => self.find_from(target.as_bytes(), 0).is_some(),
        }
    }

    fn push_highlights(&self, s: &str, mut add_span: impl FnMut(usize, usize)) {
        match self.unicode_fallback.as_deref() {
            Some(re) if !s.is_ascii() => {
                for m in re.find_iter(s).filter(|m| !m.is_empty()).take(64) {
                    add_span(m.start(), m.end());
                }
            }
            _ => {
                let bytes = s.as_bytes();
                let nlen = self.needle_lower.len();
                let mut offset = 0;
                let mut count = 0;
                while count < 64 {
                    let Some(pos) = self.find_from(bytes, offset) else {
                        break;
                    };
                    add_span(pos, pos + nlen);
                    offset = pos + nlen;
                    count += 1;
                }
            }
        }
    }
}

enum TextMatcher {
    AsciiContains(Box<Finder<'static>>),
    AsciiFoldContains(AsciiFoldMatcher),
    Regex(Regex, MatchMode),
}
enum Leaf {
    Text(TextField, TextMatcher),
    Extension(String),
    Filter(Filter),
}
enum Instr {
    Test(Leaf, bool),
    And,
    Or,
}
struct Plan {
    code: Vec<Instr>,
    case: bool,
    path: bool,
    needs_name: bool,
}
#[derive(Clone, Copy, Default)]
struct Value {
    truth: Option<bool>,
    evidence: u128,
}
impl Plan {
    fn new(q: &Search, cancel: &AtomicBool) -> Result<Self, Fault> {
        check_cancel(cancel)?;
        q.validate()?;
        let mut plan = Self {
            code: Vec::new(),
            case: q.case_sensitive,
            path: false,
            needs_name: q
                .program
                .iter()
                .any(|op| matches!(op, Op::Text { .. } | Op::Where(Filter::Extension(_)))),
        };
        let mut end = q.program.len();
        if end > 0 {
            plan.emit(&q.program, &mut end, false, cancel)?;
        }
        Ok(plan)
    }
    /// 从后向前读后缀表达式，把否定推到叶子，保留真实命中分支的高亮证据。
    fn emit(
        &mut self,
        ops: &[Op],
        end: &mut usize,
        neg: bool,
        cancel: &AtomicBool,
    ) -> Result<(), Fault> {
        check_cancel(cancel)?;
        *end -= 1;
        let n = *end;
        let leaf = match &ops[n] {
            Op::Not => return self.emit(ops, end, !neg, cancel),
            Op::And | Op::Or => {
                self.emit(ops, end, neg, cancel)?;
                self.emit(ops, end, neg, cancel)?;
                self.code.push(if matches!(ops[n], Op::And) ^ neg {
                    Instr::And
                } else {
                    Instr::Or
                });
                return Ok(());
            }
            Op::Text {
                field,
                mode,
                pattern,
            } => {
                self.path |= *field == TextField::FullPath;
                if *mode == MatchMode::Contains && pattern.is_ascii() && !pattern.is_empty() {
                    if self.case || !pattern.bytes().any(|b| b.is_ascii_alphabetic()) {
                        let finder = Finder::new(pattern.as_bytes()).into_owned();
                        Leaf::Text(*field, TextMatcher::AsciiContains(Box::new(finder)))
                    } else {
                        let needs_unicode_alias = pattern
                            .bytes()
                            .any(|b| matches!(b.to_ascii_lowercase(), b's' | b'k'));
                        let fallback = if needs_unicode_alias {
                            Some(
                                RegexBuilder::new(&regex::escape(pattern))
                                    .case_insensitive(true)
                                    .size_limit(2 << 20)
                                    .dfa_size_limit(1 << 20)
                                    .build()
                                    .map_err(|e| {
                                        let mut f =
                                            Fault::new(ErrorCode::INVALID_QUERY, &e.to_string());
                                        f.op_index = Some(n as u16);
                                        f
                                    })?,
                            )
                        } else {
                            None
                        };
                        Leaf::Text(
                            *field,
                            TextMatcher::AsciiFoldContains(AsciiFoldMatcher::new(
                                pattern, fallback,
                            )),
                        )
                    }
                } else {
                    let source = match mode {
                        MatchMode::Regex => pattern.clone(),
                        MatchMode::Contains => regex::escape(pattern),
                        MatchMode::Glob => {
                            let mut s = String::from(r"(?s:\A");
                            let mut rest = pattern.as_str();
                            while let Some(i) = rest.find(['*', '?']) {
                                if i > 0 {
                                    s.push('(');
                                    s.push_str(&regex::escape(&rest[..i]));
                                    s.push(')');
                                }
                                s.push_str(if rest.as_bytes()[i] == b'*' {
                                    ".*"
                                } else {
                                    "."
                                });
                                rest = &rest[i + 1..];
                            }
                            if !rest.is_empty() {
                                s.push('(');
                                s.push_str(&regex::escape(rest));
                                s.push(')');
                            }
                            s.push_str(r"\z)");
                            s
                        }
                    };
                    let re = RegexBuilder::new(&source)
                        .case_insensitive(!self.case)
                        .size_limit(2 << 20)
                        .dfa_size_limit(1 << 20)
                        .build()
                        .map_err(|e| {
                            let mut f = Fault::new(ErrorCode::INVALID_QUERY, &e.to_string());
                            f.op_index = Some(n as u16);
                            f
                        })?;
                    Leaf::Text(*field, TextMatcher::Regex(re, *mode))
                }
            }
            Op::Where(Filter::Extension(ext)) => {
                Leaf::Extension(if self.case { ext.clone() } else { fold(ext) })
            }
            Op::Where(f) => Leaf::Filter(f.clone()),
        };
        self.code.push(Instr::Test(leaf, neg));
        Ok(())
    }
    fn eval(&self, view: &View, h: Hit, name: &str, path: &str) -> Value {
        if self.code.is_empty() {
            return Value {
                truth: Some(true),
                evidence: 0,
            };
        }
        let mut stack = [Value::default(); 128];
        let mut sp = 0;
        let item = view.item(h);
        for (index, op) in self.code.iter().enumerate() {
            match op {
                Instr::Test(leaf, neg) => {
                    let v = match leaf {
                        Leaf::Text(field, matcher) => {
                            let target = if *field == TextField::Name {
                                name
                            } else {
                                path
                            };
                            Some(match matcher {
                                TextMatcher::AsciiContains(finder) => {
                                    finder.find(target.as_bytes()).is_some()
                                }
                                TextMatcher::AsciiFoldContains(fold_matcher) => {
                                    fold_matcher.is_match(target)
                                }
                                TextMatcher::Regex(re, _) => re.is_match(target),
                            })
                        }
                        Leaf::Extension(s) => Some(if self.case {
                            extension(name) == s
                        } else {
                            fold(extension(name)) == *s
                        }),
                        Leaf::Filter(Filter::Kind(k)) => Some(item.kind() == *k),
                        Leaf::Filter(Filter::Size(r)) => view.size(h).map(|v| inside(&v, r)),
                        Leaf::Filter(Filter::Modified(r)) => item.modified().map(|v| inside(&v, r)),
                        Leaf::Filter(Filter::Extension(_)) => unreachable!(),
                    }
                    .map(|b| b ^ neg);
                    stack[sp] = Value {
                        truth: v,
                        evidence: if v == Some(true) && !neg && matches!(leaf, Leaf::Text(..)) {
                            1u128 << index
                        } else {
                            0
                        },
                    };
                    sp += 1;
                }
                Instr::And | Instr::Or => {
                    let a = stack[sp - 2];
                    let b = stack[sp - 1];
                    let decisive = matches!(op, Instr::Or);
                    let truth = if a.truth == Some(decisive) || b.truth == Some(decisive) {
                        Some(decisive)
                    } else if a.truth.is_some() && b.truth.is_some() {
                        Some(!decisive)
                    } else {
                        None
                    };
                    sp -= 1;
                    stack[sp - 1] = Value {
                        truth,
                        evidence: if truth == Some(true) {
                            a.evidence | b.evidence
                        } else {
                            0
                        },
                    };
                }
            }
        }
        stack[0]
    }
    fn highlights(&self, mask: u128, name: &str, path: &str) -> List<Highlight, 64> {
        let mut spans = Vec::new();
        for (i, op) in self.code.iter().enumerate() {
            if mask & (1u128 << i) == 0 {
                continue;
            }
            if let Instr::Test(Leaf::Text(field, matcher), _) = op {
                let s = if *field == TextField::Name {
                    name
                } else {
                    path
                };
                let (mut byte, mut wide) = (0, 0u32);
                let mut add_span = |m_start: usize, m_end: usize| {
                    let start = wide + s[byte..m_start].encode_utf16().count() as u32;
                    wide = start + s[m_start..m_end].encode_utf16().count() as u32;
                    byte = m_end;
                    spans.push(Highlight {
                        field: *field,
                        start_u16: start,
                        end_u16: wide,
                    });
                };
                match matcher {
                    TextMatcher::AsciiContains(finder) => {
                        let needle_len = finder.needle().len();
                        for pos in finder.find_iter(s.as_bytes()).take(64) {
                            add_span(pos, pos + needle_len);
                        }
                    }
                    TextMatcher::AsciiFoldContains(fold_matcher) => {
                        fold_matcher.push_highlights(s, add_span);
                    }
                    TextMatcher::Regex(re, mode) => {
                        if *mode == MatchMode::Glob {
                            if let Some(caps) = re.captures(s) {
                                for m in caps.iter().skip(1).flatten().take(64) {
                                    add_span(m.start(), m.end());
                                }
                            }
                        } else {
                            for m in re.find_iter(s).filter(|m| !m.is_empty()).take(64) {
                                add_span(m.start(), m.end());
                            }
                        }
                    }
                }
            }
        }
        spans.sort_by_key(|h| (h.field == TextField::FullPath, h.start_u16, h.end_u16));
        let mut merged: Vec<Highlight> = Vec::new();
        for h in spans {
            if let Some(last) = merged.last_mut() {
                if last.field == h.field && h.start_u16 <= last.end_u16 {
                    last.end_u16 = last.end_u16.max(h.end_u16);
                    continue;
                }
            }
            if merged.len() == 64 {
                break;
            }
            merged.push(h);
        }
        merged.try_into().expect("高亮已限长")
    }
}

pub struct QueryResult {
    pub view: Arc<View>,
    pub hits: Vec<Hit>,
    plan: Plan,
}
impl QueryResult {
    pub fn row(&self, i: u64) -> Result<FileEntry, Fault> {
        let h = *usize::try_from(i)
            .ok()
            .and_then(|i| self.hits.get(i))
            .ok_or_else(|| Fault::new(ErrorCode::INVALID_PAGE, "行偏移无效"))?;
        let dir = &self.view.dirs[h.dir as usize];
        let item = self.view.item(h);
        let wide = self.view.path(h);
        let path = String::from_utf16_lossy(&wide);
        let name16 = dir.block.name(h.row as usize);
        let name = String::from_utf16_lossy(&name16);
        let mask = self.plan.eval(&self.view, h, &name, &path).evidence;
        Ok(FileEntry {
            id: FileId {
                volume: self.view.volumes[dir.volume].id,
                frn: item.frn,
            },
            parent_frn: dir.frn,
            kind: item.kind(),
            attributes: item.attributes,
            name_start: (wide.len() - name16.len()) as u32,
            full_path: wide
                .try_into()
                .map_err(|_| Fault::new(ErrorCode::RESOURCE_LIMIT, "路径超长"))?,
            size_bytes: self.view.size(h),
            modified_utc: item.modified(),
            highlights: self.plan.highlights(mask, &name, &path),
        })
    }
}

fn direction(o: Ordering, dir: Direction) -> Ordering {
    if dir == Direction::Desc {
        o.reverse()
    } else {
        o
    }
}
fn optional<T: Ord>(a: Option<T>, b: Option<T>, dir: Direction) -> Ordering {
    match (a, b) {
        (Some(a), Some(b)) => direction(a.cmp(&b), dir),
        (None, None) => Ordering::Equal,
        (Some(_), None) => Ordering::Less,
        _ => Ordering::Greater,
    }
}

pub fn search(view: Arc<View>, q: &Search, cancel: &AtomicBool) -> Result<QueryResult, Fault> {
    let plan = Plan::new(q, cancel)?;
    let parts: Result<Vec<Vec<Hit>>, Fault> = view
        .dirs
        .par_iter()
        .enumerate()
        .map(|(di, d)| {
            let mut found = Vec::new();
            check_cancel(cancel)?;
            if !q.volumes.is_empty() && !q.volumes.contains(&view.volumes[d.volume].id) {
                return Ok(found);
            }
            let prefix = if plan.path {
                let mut p = String::from_utf16_lossy(&view.parent_path(di));
                if !p.ends_with('\\') {
                    p.push('\\')
                }
                p
            } else {
                String::new()
            };
            let mut path = prefix.clone();
            for (i, shown) in d.visible.iter().enumerate() {
                if i % 256 == 0 {
                    check_cancel(cancel)?
                }
                if !*shown {
                    continue;
                }
                let h = Hit {
                    dir: di as u32,
                    row: i as u32,
                };
                let name = if plan.needs_name {
                    d.block.text(i)
                } else {
                    std::borrow::Cow::Borrowed("")
                };
                if plan.path {
                    path.truncate(prefix.len());
                    path.push_str(&name);
                }
                if plan.eval(&view, h, &name, &path).truth == Some(true) {
                    found.push(h)
                }
            }
            Ok(found)
        })
        .collect();
    let mut hits: Vec<_> = parts?.into_iter().flatten().collect();
    if q.duplicates != Duplicates::Off {
        let key = |h: Hit| {
            let it = view.item(h);
            if it.directory() {
                return None;
            }
            let name = if q.duplicates != Duplicates::SameSize {
                let name = view.dirs[h.dir as usize].block.text(h.row as usize);
                Some(if q.case_sensitive {
                    name.into_owned()
                } else {
                    fold(&name)
                })
            } else {
                None
            };
            let size = if q.duplicates != Duplicates::SameName {
                Some(it.file_size()?)
            } else {
                None
            };
            Some((name, size))
        };
        let mut groups = HashMap::new();
        for &h in &hits {
            check_cancel(cancel)?;
            if let Some(k) = key(h) {
                let id = (view.dirs[h.dir as usize].volume, view.item(h).frn);
                let (first, dup) = groups.entry(k).or_insert((id, false));
                *dup |= *first != id;
            }
        }
        hits.retain(|&h| key(h).is_some_and(|k| groups[&k].1));
    }
    if q.sort.field == SortField::IndexOrder {
        if q.sort.direction == Direction::Desc {
            hits.reverse()
        }
    } else {
        let cmp_text = |a: &str, b: &str| {
            if q.case_sensitive {
                a.cmp(b)
            } else {
                a.case_fold_with(Variant::Simple, Locale::NonTurkic)
                    .cmp(b.case_fold_with(Variant::Simple, Locale::NonTurkic))
            }
        };
        let names = |a: Hit, b: Hit| {
            if q.sort.field == SortField::FullPath && a.dir != b.dir {
                return cmp_text(
                    &String::from_utf16_lossy(&view.path(a)),
                    &String::from_utf16_lossy(&view.path(b)),
                );
            }
            let left = view.dirs[a.dir as usize].block.text(a.row as usize);
            let right = view.dirs[b.dir as usize].block.text(b.row as usize);
            if q.sort.field == SortField::Extension {
                cmp_text(extension(&left), extension(&right))
            } else {
                cmp_text(&left, &right)
            }
        };
        let cmp = |a: &Hit, b: &Hit| {
            let (ia, ib) = (view.item(*a), view.item(*b));
            let main = match q.sort.field {
                SortField::Size => optional(view.size(*a), view.size(*b), q.sort.direction),
                SortField::Modified => optional(ia.modified(), ib.modified(), q.sort.direction),
                _ => direction(names(*a, *b), q.sort.direction),
            };
            main.then_with(|| {
                let da = &view.dirs[a.dir as usize];
                let db = &view.dirs[b.dir as usize];
                (view.volumes[da.volume].id, ia.frn, da.frn)
                    .cmp(&(view.volumes[db.volume].id, ib.frn, db.frn))
                    .then_with(|| {
                        da.block
                            .name(a.row as usize)
                            .cmp(&db.block.name(b.row as usize))
                    })
            })
        };
        // 分块排序与归并均可取消，比较过程中始终保持一致的排序关系。
        const CHUNK: usize = 1024;
        hits.par_chunks_mut(CHUNK).try_for_each(|chunk| {
            check_cancel(cancel)?;
            chunk.sort_unstable_by(cmp);
            Ok::<_, Fault>(())
        })?;
        let mut width = CHUNK;
        let mut scratch = Vec::with_capacity(hits.len());
        while width < hits.len() {
            scratch.clear();
            for pair in hits.chunks(width.saturating_mul(2)) {
                let (a, b) = pair.split_at(width.min(pair.len()));
                let (mut i, mut j) = (0, 0);
                while i < a.len() && j < b.len() {
                    if (i + j) % 256 == 0 {
                        check_cancel(cancel)?
                    }
                    if cmp(&a[i], &b[j]) != Ordering::Greater {
                        scratch.push(a[i]);
                        i += 1
                    } else {
                        scratch.push(b[j]);
                        j += 1
                    }
                }
                scratch.extend_from_slice(&a[i..]);
                scratch.extend_from_slice(&b[j..]);
            }
            std::mem::swap(&mut hits, &mut scratch);
            width = width.saturating_mul(2);
        }
    }
    check_cancel(cancel)?;
    Ok(QueryResult { view, hits, plan })
}
