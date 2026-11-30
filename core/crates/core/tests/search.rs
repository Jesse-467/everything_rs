use rs_index_core::{search, DirMap, DirectoryBlock, View, Volume, DIRECTORY, REPARSE};
use rs_protocol::*;
use std::{
    collections::HashMap,
    sync::{atomic::AtomicBool, Arc},
};

type TestEntry<'a> = (u64, &'a str, u32, Option<u64>, Option<i64>);
fn block(items: &[TestEntry<'_>]) -> Arc<DirectoryBlock> {
    let mut b = DirectoryBlock::default();
    for &(id, s, attrs, size, time) in items {
        b.push(id, &s.encode_utf16().collect::<Vec<_>>(), attrs, size, time)
            .unwrap()
    }
    Arc::new(b)
}
fn view(hide: bool) -> Arc<View> {
    let root = block(&[
        (10, "docs", DIRECTORY, None, Some(7)),
        (90, "junction", DIRECTORY | REPARSE, None, None),
        (2, "TOP.TXT", 0, Some(8), Some(20)),
        (3, "unknown", 0, None, None),
    ]);
    let docs = block(&[
        (11, "sub", DIRECTORY, None, Some(11)),
        (4, "😀Report.PDF", 0, Some(12), Some(30)),
        (5, "other.pdf", 0, Some(8), Some(15)),
        (2, "alias.txt", 0, Some(8), Some(20)),
    ]);
    let sub = block(&[
        (6, "TOP.TXT", 0, Some(4), Some(40)),
        (7, ".env", 0, Some(0), Some(1)),
    ]);
    let vol = Arc::new(Volume {
        id: [1; 16],
        root: 1,
        mount: "D:\\".encode_utf16().collect(),
        dirs: DirMap::from(HashMap::from([(1, root), (10, docs), (11, sub)])),
    });
    Arc::new(
        View::build(vec![vol], &AtomicBool::new(false), |_, frn, _, d| {
            Ok((!hide || frn != 11).then(|| vec![true; d.rows.len()]))
        })
        .unwrap(),
    )
}
fn query(ops: Vec<Op>) -> Search {
    Search {
        volumes: VolumeIds::default(),
        program: ops.try_into().unwrap(),
        case_sensitive: false,
        sort: Sort {
            field: SortField::IndexOrder,
            direction: Direction::Asc,
        },
        duplicates: Duplicates::Off,
    }
}
#[test]
fn unchanged_directory_visibility_survives_a_data_only_update() {
    let old = view(false);
    let mut volume = (*old.volumes[0]).clone();
    volume
        .dirs
        .insert(11, block(&[(6, "TOP.TXT", 0, Some(22), Some(41))]));
    let mut opened = Vec::new();
    let refreshed = View::build_reusing(
        vec![Arc::new(volume)],
        &AtomicBool::new(false),
        Some(&old),
        |_, frn, _, b| {
            opened.push(frn);
            Ok(Some(vec![true; b.rows.len()]))
        },
    )
    .unwrap();
    assert_eq!(opened, vec![11]);
    let row = rs_index_core::Hit { dir: 0, row: 0 };
    assert_eq!(old.size(row), Some(32));
    assert_eq!(refreshed.size(row), Some(50));
}
fn text(field: TextField, mode: MatchMode, s: &str) -> Op {
    Op::Text {
        field,
        mode,
        pattern: s.to_owned(),
    }
}
fn run(v: Arc<View>, q: &Search) -> Vec<FileEntry> {
    let r = search(v, q, &AtomicBool::new(false)).unwrap();
    (0..r.hits.len())
        .map(|i| r.row(i as u64).unwrap())
        .collect()
}
#[test]
fn boolean_unicode_full_path_and_highlight_offsets() {
    let q = query(vec![
        text(TextField::Name, MatchMode::Contains, "report"),
        text(TextField::FullPath, MatchMode::Glob, "*\\docs\\*.pdf"),
        Op::And,
        text(TextField::Name, MatchMode::Regex, "^other"),
        Op::Not,
        Op::And,
    ]);
    let rows = run(view(false), &q);
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].highlights[0],
        Highlight {
            field: TextField::Name,
            start_u16: 2,
            end_u16: 8
        }
    );
    assert_eq!(
        rows[0].highlights.last().unwrap().end_u16,
        rows[0].full_path.len() as u32
    );
    let mut c = q.clone();
    c.case_sensitive = true;
    assert!(run(view(false), &c).is_empty());
    let double = query(vec![
        text(TextField::Name, MatchMode::Regex, r"😀."),
        Op::Not,
        Op::Not,
    ]);
    assert_eq!(run(view(false), &double)[0].highlights[0].end_u16, 3);
    let r = query(vec![
        text(TextField::Name, MatchMode::Contains, "report"),
        text(TextField::Name, MatchMode::Contains, "other"),
        Op::And,
        text(TextField::Name, MatchMode::Regex, "PDF$"),
        Op::Or,
    ]);
    assert!(run(view(false), &r)
        .iter()
        .all(|row| row.highlights.len() == 1));
}
#[test]
fn directory_totals_ranges_and_unknowns() {
    let size = |min, max| {
        Op::Where(Filter::Size(HalfOpen {
            start_inclusive: Some(min),
            end_exclusive: Some(max),
        }))
    };
    let q = query(vec![
        Op::Where(Filter::Kind(EntryKind::Directory)),
        size(32, 33),
        Op::And,
    ]);
    let rows = run(view(false), &q);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id.frn, 10);
    assert!(run(view(true), &q).is_empty());
    let dirs = run(
        view(true),
        &query(vec![Op::Where(Filter::Kind(EntryKind::Directory))]),
    );
    assert!(dirs.iter().all(|d| d.size_bytes.is_none()));
    let q = query(vec![size(8, 9), Op::Not]);
    assert!(run(view(false), &q)
        .iter()
        .all(|r| r.size_bytes.is_some() && r.size_bytes != Some(8)));
    let q = query(vec![
        Op::Where(Filter::Extension("PDF".into())),
        Op::Where(Filter::Modified(HalfOpen {
            start_inclusive: Some(15),
            end_exclusive: Some(30),
        })),
        Op::And,
    ]);
    let matched = run(view(false), &q);
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].id.frn, 5);
}
#[test]
fn every_sort_order_and_duplicate_group() {
    let v = view(false);
    for field in [
        SortField::Name,
        SortField::FullPath,
        SortField::Extension,
        SortField::Size,
        SortField::Modified,
        SortField::IndexOrder,
    ] {
        let mut q = query(vec![]);
        q.sort.field = field;
        let mut asc = run(v.clone(), &q);
        q.sort.direction = Direction::Desc;
        let mut desc = run(v.clone(), &q);
        for rows in [&mut asc, &mut desc] {
            if field == SortField::Size {
                assert!(rows.last().unwrap().size_bytes.is_none());
                rows.retain(|r| r.size_bytes.is_some())
            }
            if field == SortField::Modified {
                assert!(rows.last().unwrap().modified_utc.is_none());
                rows.retain(|r| r.modified_utc.is_some())
            }
        }
        let key = |r: &FileEntry| {
            let n = String::from_utf16_lossy(&r.full_path[r.name_start as usize..]).to_lowercase();
            match field {
                SortField::Name => n,
                SortField::FullPath => String::from_utf16_lossy(&r.full_path).to_lowercase(),
                SortField::Extension => n
                    .rsplit_once('.')
                    .filter(|(b, _)| !b.is_empty())
                    .map_or("", |(_, e)| e)
                    .to_owned(),
                SortField::Size => format!("{:020}", r.size_bytes.unwrap()),
                SortField::Modified => format!("{:020}", r.modified_utc.unwrap()),
                SortField::IndexOrder => String::new(),
            }
        };
        assert!(asc.windows(2).all(|a| key(&a[0]) <= key(&a[1])));
        assert!(desc.windows(2).all(|a| key(&a[0]) >= key(&a[1])));
        if field == SortField::IndexOrder {
            desc.reverse();
            assert_eq!(asc, desc)
        }
    }
    let mut q = query(vec![]);
    q.duplicates = Duplicates::SameName;
    assert_eq!(run(v.clone(), &q).len(), 2);
    q.duplicates = Duplicates::SameSize;
    assert_eq!(run(v.clone(), &q).len(), 3);
    q.duplicates = Duplicates::SameNameAndSize;
    assert!(run(v.clone(), &q).is_empty());
    q = query(vec![Op::Where(Filter::Extension("txt".into()))]);
    q.duplicates = Duplicates::SameSize;
    assert!(run(v, &q).is_empty());
}
#[test]
fn cancellation_invalid_regex_and_volume_selection() {
    let mut q = query(vec![text(TextField::Name, MatchMode::Regex, "(")]);
    let error = search(view(false), &q, &AtomicBool::new(false))
        .err()
        .unwrap();
    assert_eq!(error.code, ErrorCode::INVALID_QUERY);
    assert_eq!(error.op_index, Some(0));
    q = query(vec![]);
    assert_eq!(
        search(view(false), &q, &AtomicBool::new(true))
            .err()
            .unwrap()
            .code,
        ErrorCode::CANCELLED
    );
    q.volumes = vec![[9; 16]].try_into().unwrap();
    assert!(run(view(false), &q).is_empty());
}
