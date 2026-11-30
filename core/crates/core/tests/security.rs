//! 核心安全测试套件：
//! - ACL / 目录可见性隔离（受限目录绝不泄露名称、路径、总数、目录大小或重复文件组）；
//! - 重解析点与目录环隔离（`DIRECTORY | REPARSE` 仅显示入口，永不遍历子节点）；
//! - 恶意/对抗查询防御（超大正则拒绝、RPN 栈越界拒绝、孤立 UTF-16 代理项与非 BMP 高亮安全）；
//! - `AsciiFoldContains` 与 Unicode 折叠（`ſ` / `K`）语义一致性；
//! - 64 分片 `DirMap` 写时复制（CoW）快照隔离与未修改分片零拷贝共享。

use rs_index_core::{
    search, DirMap, DirectoryBlock, View, Volume, DIRECTORY, REPARSE,
};
use rs_protocol::*;
use std::sync::{atomic::AtomicBool, Arc};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

type BlockEntry<'a> = (u64, &'a str, u32, Option<u64>, Option<i64>);
fn block(entries: &[BlockEntry<'_>]) -> Arc<DirectoryBlock> {
    let mut b = DirectoryBlock::default();
    for &(frn, name, attrs, size, mtime) in entries {
        b.push(frn, &wide(name), attrs, size, mtime).unwrap();
    }
    Arc::new(b)
}

fn make_query(ops: Vec<Op>, case_sensitive: bool, duplicates: Duplicates) -> Search {
    Search {
        volumes: VolumeIds::default(),
        program: ops.try_into().unwrap(),
        case_sensitive,
        sort: Sort {
            field: SortField::IndexOrder,
            direction: Direction::Asc,
        },
        duplicates,
    }
}

#[test]
fn acl_isolation_never_leaks_hidden_files_sizes_or_duplicate_groups() {
    // 目录树：
    // D:\
    //   public\secret_twin.txt (1024 B)
    //   restricted\secret_twin.txt (1024 B)  <-- 当前令牌无权列举 restricted
    //   restricted\ceo_salary.xlsx (9999 B)
    let root = block(&[
        (10, "public", DIRECTORY, None, Some(10)),
        (20, "restricted", DIRECTORY, None, Some(20)),
    ]);
    let public_dir = block(&[(101, "secret_twin.txt", 0, Some(1024), Some(100))]);
    let restricted_dir = block(&[
        (201, "secret_twin.txt", 0, Some(1024), Some(200)),
        (202, "ceo_salary.xlsx", 0, Some(9999), Some(201)),
    ]);

    let mut dirs = DirMap::new();
    dirs.insert(1, root);
    dirs.insert(10, public_dir);
    dirs.insert(20, restricted_dir);

    let vol = Arc::new(Volume {
        id: [7; 16],
        root: 1,
        mount: wide(r"D:\"),
        dirs,
    });

    let cancel = AtomicBool::new(false);
    let view = Arc::new(
        View::build(vec![vol], &cancel, |_, frn, _, b| {
            // 拒绝访问 frn == 20 (restricted)
            Ok((frn != 20).then(|| vec![true; b.rows.len()]))
        })
        .unwrap(),
    );

    // 1. 搜索受限文件名必须返回 0 命中
    let q_hidden = make_query(
        vec![Op::Text {
            field: TextField::Name,
            mode: MatchMode::Contains,
            pattern: "ceo_salary".into(),
        }],
        false,
        Duplicates::Off,
    );
    let res = search(view.clone(), &q_hidden, &cancel).unwrap();
    assert_eq!(res.hits.len(), 0, "受限目录内文件名绝不能泄露");

    // 2. 全路径搜索受限目录子路径也必须为 0 命中（只允许看到入口目录名 restricted 本身，不含子项）
    let q_path = make_query(
        vec![Op::Text {
            field: TextField::FullPath,
            mode: MatchMode::Contains,
            pattern: r"restricted\secret".into(),
        }],
        false,
        Duplicates::Off,
    );
    let res_path = search(view.clone(), &q_path, &cancel).unwrap();
    assert_eq!(res_path.hits.len(), 0);

    // 3. 查重（同名/同大小/同名同大小）绝不能因为受限目录存在相同文件就把 public 里的单文件标记为重复！
    for mode in [
        Duplicates::SameName,
        Duplicates::SameSize,
        Duplicates::SameNameAndSize,
    ] {
        let q_dup = make_query(vec![], false, mode);
        let res_dup = search(view.clone(), &q_dup, &cancel).unwrap();
        assert_eq!(
            res_dup.hits.len(),
            0,
            "查重模式 {mode:?} 绝不能通过重复组侧信道泄露受限目录内的文件"
        );
    }

    // 4. 受限目录本身的大小必须为 None（未知），不能暴露其内部字节数
    let q_restricted_entry = make_query(
        vec![Op::Text {
            field: TextField::Name,
            mode: MatchMode::Contains,
            pattern: "restricted".into(),
        }],
        false,
        Duplicates::Off,
    );
    let res_dir = search(view, &q_restricted_entry, &cancel).unwrap();
    assert_eq!(res_dir.hits.len(), 1);
    let entry = res_dir.row(0).unwrap();
    assert_eq!(entry.size_bytes, None, "不可列举目录的大小必须隐藏为 None");
}

#[test]
fn reparse_point_cycle_is_never_traversed() {
    // 构造指向根目录的循环重解析点：D:\loop_link (frn=1, DIRECTORY | REPARSE)
    let root = block(&[
        (1, "loop_link", DIRECTORY | REPARSE, None, Some(1)),
        (2, "normal.txt", 0, Some(42), Some(2)),
    ]);
    let mut dirs = DirMap::new();
    dirs.insert(1, root);

    let vol = Arc::new(Volume {
        id: [9; 16],
        root: 1,
        mount: wide(r"D:\"),
        dirs,
    });

    let cancel = AtomicBool::new(false);
    let mut visited_frns = Vec::new();
    let view = Arc::new(
        View::build(vec![vol], &cancel, |_, frn, _, b| {
            visited_frns.push(frn);
            Ok(Some(vec![true; b.rows.len()]))
        })
        .unwrap(),
    );
    assert_eq!(visited_frns, vec![1], "重解析点不得触发循环遍历");

    let res = search(view, &make_query(vec![], false, Duplicates::Off), &cancel).unwrap();
    assert_eq!(res.hits.len(), 2);
}

#[test]
fn adversarial_regex_and_rpn_queries_are_safely_rejected() {
    let root = block(&[(2, "alpha.txt", 0, Some(10), Some(1))]);
    let mut dirs = DirMap::new();
    dirs.insert(1, root);
    let vol = Arc::new(Volume {
        id: [3; 16],
        root: 1,
        mount: wide(r"D:\"),
        dirs,
    });
    let cancel = AtomicBool::new(false);
    let view = Arc::new(
        View::build(vec![vol], &cancel, |_, _, _, b| {
            Ok(Some(vec![true; b.rows.len()]))
        })
        .unwrap(),
    );

    // 1. 超大正则（触发 RegexBuilder::size_limit）必须返回 INVALID_QUERY 而非 OOM/panic
    let giant_regex = make_query(
        vec![Op::Text {
            field: TextField::Name,
            mode: MatchMode::Regex,
            pattern: "(a|b|c|d){100000}".into(),
        }],
        false,
        Duplicates::Off,
    );
    let err = search(view.clone(), &giant_regex, &cancel)
        .err()
        .expect("超大正则必须被拒绝");
    assert_eq!(err.code, ErrorCode::INVALID_QUERY);

    // 2. 非法 RPN（孤立 And 导致栈下溢）必须被 validate() 拒绝
    let bad_rpn = make_query(vec![Op::And], false, Duplicates::Off);
    let err = search(view, &bad_rpn, &cancel)
        .err()
        .expect("非法 RPN 栈下溢必须被拒绝");
    assert_eq!(err.code, ErrorCode::INVALID_QUERY);
}

#[test]
fn ascii_fold_fast_path_preserves_unicode_case_folding_and_surrogate_safety() {
    // 包含：
    // - 普通大小写混合 ASCII
    // - Unicode 特殊折叠字符：\u{017F} (ſ -> s) 与 \u{212A} (K -> k)
    // - 孤立 UTF-16 代理项 (0xD800) 与非 BMP Emoji (😀)
    let mut b = DirectoryBlock::default();
    b.push(10, &wide("Cargo_Report.PDF"), 0, Some(10), Some(1))
        .unwrap();
    b.push(11, &wide("te\u{017F}t_\u{212A}elvin.txt"), 0, Some(20), Some(2))
        .unwrap();
    let mut weird = vec![0xD83D, 0xDE00, b'_' as u16, 0xD800, b'_' as u16];
    weird.extend("KeyWord.rs".encode_utf16());
    b.push(12, &weird, 0, Some(30), Some(3)).unwrap();

    let mut dirs = DirMap::new();
    dirs.insert(1, Arc::new(b));
    let vol = Arc::new(Volume {
        id: [4; 16],
        root: 1,
        mount: wide(r"D:\"),
        dirs,
    });
    let cancel = AtomicBool::new(false);
    let view = Arc::new(
        View::build(vec![vol], &cancel, |_, _, _, blk| {
            Ok(Some(vec![true; blk.rows.len()]))
        })
        .unwrap(),
    );

    // 1. 忽略大小写 ASCII 命中（走 memchr2 AsciiFoldContains）
    let q_fold = make_query(
        vec![Op::Text {
            field: TextField::Name,
            mode: MatchMode::Contains,
            pattern: "cargo_report".into(),
        }],
        false,
        Duplicates::Off,
    );
    let r = search(view.clone(), &q_fold, &cancel).unwrap();
    assert_eq!(r.hits.len(), 1);
    let row = r.row(0).unwrap();
    assert_eq!(row.highlights.len(), 1);
    assert_eq!((row.highlights[0].start_u16, row.highlights[0].end_u16), (0, 12));

    // 2. 含 s/k 的忽略大小写查询必须准确命中 ſ / K（Unicode 折叠兼容）
    for pat in ["test", "kelvin"] {
        let q = make_query(
            vec![Op::Text {
                field: TextField::Name,
                mode: MatchMode::Contains,
                pattern: pat.into(),
            }],
            false,
            Duplicates::Off,
        );
        let r = search(view.clone(), &q, &cancel).unwrap();
        assert_eq!(r.hits.len(), 1, "Unicode 折叠查询 {pat} 应命中");
    }

    // 3. 含非 BMP emoji 与孤立代理项的文件名高亮偏移不得越界或 panic
    let q_weird = make_query(
        vec![Op::Text {
            field: TextField::Name,
            mode: MatchMode::Contains,
            pattern: "keyword".into(),
        }],
        false,
        Duplicates::Off,
    );
    let r_weird = search(view, &q_weird, &cancel).unwrap();
    assert_eq!(r_weird.hits.len(), 1);
    let entry = r_weird.row(0).unwrap();
    assert_eq!(entry.highlights.len(), 1);
    // 😀(2) + _(1) + U+FFFD(1) + _(1) = 5 UTF-16 code units before "KeyWord"
    assert_eq!(
        (entry.highlights[0].start_u16, entry.highlights[0].end_u16),
        (5, 12)
    );
}

#[test]
fn sharded_dirmap_cow_isolates_snapshots_and_shares_untouched_shards() {
    let mut dirs = DirMap::with_capacity(256);
    for frn in 1..=256u64 {
        dirs.insert(frn, block(&[(frn * 1000, "a.txt", 0, Some(frn), Some(1))]));
    }
    let snapshot = dirs.clone();
    assert_eq!(snapshot.len(), 256);

    // 仅修改 frn = 1
    dirs.insert(1, block(&[(1000, "updated.txt", 0, Some(9999), Some(2))]));

    // 旧快照数据完全不受影响
    assert_eq!(snapshot[&1].rows[0].file_size(), Some(1));
    assert_eq!(dirs[&1].rows[0].file_size(), Some(9999));

    // 未修改分片必须保持 Arc 指针相等（零拷贝共享）
    let shared_count = (2..=256u64)
        .filter(|&frn| snapshot.shard_ptr_eq(&dirs, frn))
        .count();
    assert!(
        shared_count >= 240,
        "绝大多数未改动分片应保持 CoW 零拷贝共享，实际={shared_count}"
    );
}
