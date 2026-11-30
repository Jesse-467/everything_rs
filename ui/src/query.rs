//! 查询编译器：将用户输入 + 内置筛选器 + 匹配选项编译为 rs_protocol::Search（RPN 后缀表达式）。

use rs_protocol::{
    Duplicates, EntryKind, Filter, MatchMode, Op, Program, Search, Sort, TextField, VolumeIds,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BuiltinFilter {
    All,
    Images,
    Videos,
    Documents,
    Archives,
}

impl BuiltinFilter {
    pub const ALL: [BuiltinFilter; 5] = [
        BuiltinFilter::All,
        BuiltinFilter::Images,
        BuiltinFilter::Videos,
        BuiltinFilter::Documents,
        BuiltinFilter::Archives,
    ];

    pub fn label(self) -> &'static str {
        match self {
            BuiltinFilter::All => "全部",
            BuiltinFilter::Images => "图片",
            BuiltinFilter::Videos => "视频",
            BuiltinFilter::Documents => "文档",
            BuiltinFilter::Archives => "压缩包",
        }
    }

    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            BuiltinFilter::All => &[],
            BuiltinFilter::Images => &["png", "jpg", "jpeg", "webp", "gif", "bmp", "svg", "ico"],
            BuiltinFilter::Videos => &["mp4", "mkv", "mov", "avi", "wmv", "flv", "webm"],
            BuiltinFilter::Documents => &["pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "md", "txt"],
            BuiltinFilter::Archives => &["zip", "7z", "rar", "tar", "gz", "xz"],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QueryState {
    pub input: String,
    pub filter: BuiltinFilter,
    pub use_regex: bool,
    pub case_sensitive: bool,
    pub match_path: bool,
    pub sort: Sort,
}

impl QueryState {
    /// 编译为符合 rs_protocol::Search::validate() 约束的后缀表达式（RPN）。
    pub fn compile(&self) -> Result<Search, String> {
        let mut ops: Vec<Op> = Vec::new();
        let mut expr_count: usize = 0;

        // 1. 文本搜索项
        let trimmed = self.input.trim();
        let field = if self.match_path {
            TextField::FullPath
        } else {
            TextField::Name
        };

        if !trimmed.is_empty() {
            if self.use_regex {
                // 正则模式下整串作为一个 Regex Op，避免空格拆分破坏正则语义
                ops.push(Op::Text {
                    field,
                    mode: MatchMode::Regex,
                    pattern: trimmed.to_owned(),
                });
                expr_count += 1;
            } else {
                // 非正则模式：按空白分词，多词隐式 AND；支持 `!词` 取反、`ext:pdf`、`path:a/b`、`folder:`、`file:`，以及含 `\` 或 `/` 自动按全路径匹配
                for raw_token in trimmed.split_whitespace() {
                    let (negated, token) = if let Some(rest) = raw_token.strip_prefix('!') {
                        (true, rest)
                    } else {
                        (false, raw_token)
                    };
                    if token.is_empty() {
                        continue;
                    }

                    let op = if let Some(ext) = token
                        .strip_prefix("ext:")
                        .or_else(|| token.strip_prefix("EXT:"))
                    {
                        let clean = ext.trim_start_matches('.');
                        if clean.is_empty() {
                            continue;
                        }
                        Op::Where(Filter::Extension(clean.to_owned()))
                    } else if let Some(path_expr) = token
                        .strip_prefix("path:")
                        .or_else(|| token.strip_prefix("PATH:"))
                    {
                        let segments: Vec<&str> = path_expr
                            .split(['/', '\\'])
                            .filter(|seg| !seg.is_empty())
                            .collect();
                        if segments.is_empty() {
                            continue;
                        }
                        if segments.len() == 1 {
                            let seg = segments[0];
                            let mode = if seg.contains('*') || seg.contains('?') {
                                MatchMode::Glob
                            } else {
                                MatchMode::Contains
                            };
                            Op::Text {
                                field: TextField::FullPath,
                                mode,
                                pattern: seg.to_owned(),
                            }
                        } else {
                            let glob = format!("*{}*", segments.join("*"));
                            Op::Text {
                                field: TextField::FullPath,
                                mode: MatchMode::Glob,
                                pattern: glob,
                            }
                        }
                    } else if token.eq_ignore_ascii_case("folder:") {
                        Op::Where(Filter::Kind(EntryKind::Directory))
                    } else if token.eq_ignore_ascii_case("file:") {
                        Op::Where(Filter::Kind(EntryKind::File))
                    } else if token.contains('\\') || token.contains('/') {
                        let normalized = token.replace('/', "\\");
                        let mode = if normalized.contains('*') || normalized.contains('?') {
                            MatchMode::Glob
                        } else {
                            MatchMode::Contains
                        };
                        Op::Text {
                            field: TextField::FullPath,
                            mode,
                            pattern: normalized,
                        }
                    } else {
                        let mode = if token.contains('*') || token.contains('?') {
                            MatchMode::Glob
                        } else {
                            MatchMode::Contains
                        };
                        Op::Text {
                            field,
                            mode,
                            pattern: token.to_owned(),
                        }
                    };

                    ops.push(op);
                    if negated {
                        ops.push(Op::Not);
                    }
                    expr_count += 1;
                    if expr_count > 1 {
                        ops.push(Op::And);
                    }
                }
            }
        }

        // 2. 内置筛选器（多个 Extension 用 OR 组合，再与文本查询用 AND 组合）
        let exts = self.filter.extensions();
        if !exts.is_empty() {
            for (i, ext) in exts.iter().enumerate() {
                ops.push(Op::Where(Filter::Extension((*ext).to_owned())));
                if i > 0 {
                    ops.push(Op::Or);
                }
            }
            if expr_count > 0 {
                ops.push(Op::And);
            }
        }

        let program: Program = ops
            .try_into()
            .map_err(|_| "查询指令数量超过协议上限 (128)".to_owned())?;

        let search = Search {
            volumes: VolumeIds::default(),
            program,
            case_sensitive: self.case_sensitive,
            sort: self.sort,
            duplicates: Duplicates::Off,
        };
        search
            .validate()
            .map_err(|f| format!("查询校验失败 (code={}): {}", f.code.0, f.message))?;
        Ok(search)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rs_protocol::{Direction, SortField};

    fn base_query(input: &str) -> QueryState {
        QueryState {
            input: input.to_owned(),
            filter: BuiltinFilter::All,
            use_regex: false,
            case_sensitive: false,
            match_path: false,
            sort: Sort {
                field: SortField::IndexOrder,
                direction: Direction::Asc,
            },
        }
    }

    #[test]
    fn compiles_path_prefix_and_backslash_auto_fullpath() {
        let q1 = base_query("path:core/crates").compile().unwrap();
        assert_eq!(q1.program.len(), 1);
        match &q1.program[0] {
            Op::Text { field, mode, pattern } => {
                assert_eq!(*field, TextField::FullPath);
                assert_eq!(*mode, MatchMode::Glob);
                assert_eq!(pattern, "*core*crates*");
            }
            other => panic!("unexpected op: {other:?}"),
        }

        let q2 = base_query(r"ui\src !test ext:rs").compile().unwrap();
        assert!(q2.program.iter().any(|op| matches!(
            op,
            Op::Text { field: TextField::FullPath, mode: MatchMode::Contains, pattern } if pattern == r"ui\src"
        )));
        assert!(q2.program.iter().any(|op| matches!(op, Op::Not)));
        assert!(q2.program.iter().any(|op| matches!(
            op,
            Op::Where(Filter::Extension(ext)) if ext == "rs"
        )));
    }
}
