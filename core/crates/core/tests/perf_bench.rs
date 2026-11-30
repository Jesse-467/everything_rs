//! 确定性合成语料与性能基准测试套件：
//! - 默认 `cargo test` 运行 10,000 条目快速冒烟性能测试（< 50ms）；
//! - 百万级验收基准：`cargo test --release -p rs-index-core --test perf_bench -- --ignored --nocapture`
//!   统计 1,000,000 条目语料下：
//!   1. `DirMap` 64 分片 CoW 快照克隆耗时；
//!   2. 区分大小写 ASCII 子串（`memchr::memmem`）P50 / P95；
//!   3. 默认忽略大小写 ASCII 子串（`memchr2` + `AsciiFoldMatcher`）P50 / P95；
//!   4. 扩展名 + 大小区间组合查询 P50 / P95；
//!   5. 全路径通配符（`FullPath` + `Glob`）P50 / P95；
//!   6. 修改时间降序排序 + 首屏 100 行视口物化耗时。

use rs_index_core::{search, DirMap, DirectoryBlock, View, Volume, DIRECTORY};
use rs_protocol::*;
use std::{
    sync::{atomic::AtomicBool, Arc},
    time::Instant,
};

struct XorShift64(u64);
impl XorShift64 {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
}

fn build_synthetic_volume(dir_count: usize, files_per_dir: usize) -> Volume {
    let prefixes = [
        "report", "Cargo", "invoice", "backup", "design", "Meeting", "项目计划", "日志",
        "snapshot", "archive", "config", "README", "shader", "dataset",
    ];
    let exts = ["rs", "pdf", "docx", "png", "mp4", "json", "md", "log", "zip", "txt"];
    let mut rng = XorShift64(0x9E37_79B9_7F4A_7C15);

    let mut dirs = DirMap::with_capacity(dir_count + 1);
    let mut root_block = DirectoryBlock::default();
    let mut next_frn = 10u64;

    for d in 0..dir_count {
        let dir_frn = next_frn;
        next_frn += 1;
        let dir_name = format!("folder_{d:05}");
        let dir_w: Vec<u16> = dir_name.encode_utf16().collect();
        root_block
            .push(dir_frn, &dir_w, DIRECTORY, None, Some(133_000_000_000_000_000))
            .unwrap();

        let mut blk = DirectoryBlock::default();
        for f in 0..files_per_dir {
            let file_frn = next_frn;
            next_frn += 1;
            let p = prefixes[(rng.next() as usize) % prefixes.len()];
            let e = exts[(rng.next() as usize) % exts.len()];
            let num = (rng.next() % 10_000) as u32;
            let name = format!("{p}_{d}_{f}_{num}.{e}");
            let w: Vec<u16> = name.encode_utf16().collect();
            let size = (rng.next() % (64 * 1024 * 1024)) as u64;
            let mtime = 133_000_000_000_000_000 + (rng.next() % 100_000_000) as i64;
            blk.push(file_frn, &w, 0, Some(size), Some(mtime)).unwrap();
        }
        dirs.insert(dir_frn, Arc::new(blk));
    }
    dirs.insert(1, Arc::new(root_block));

    Volume {
        id: [0xAB; 16],
        mount: r"C:\".encode_utf16().collect(),
        root: 1,
        dirs,
    }
}

fn measure_percentiles(runs: usize, mut f: impl FnMut() -> usize) -> (u128, u128, usize) {
    let mut samples_us = Vec::with_capacity(runs);
    let mut last_hits = 0;
    for _ in 0..runs {
        let t = Instant::now();
        last_hits = f();
        samples_us.push(t.elapsed().as_micros());
    }
    samples_us.sort_unstable();
    let p50 = samples_us[(samples_us.len() - 1) / 2];
    let p95 = samples_us[((samples_us.len() - 1) * 95) / 100];
    (p50, p95, last_hits)
}

fn make_search(ops: Vec<Op>, case_sensitive: bool, sort: Sort) -> Search {
    Search {
        volumes: VolumeIds::default(),
        program: ops.try_into().unwrap(),
        case_sensitive,
        sort,
        duplicates: Duplicates::Off,
    }
}

#[test]
fn perf_smoke_10k_entries() {
    // 500 目录 × 20 文件 = 10,000 文件 + 500 目录
    let vol = build_synthetic_volume(500, 20);
    let t_clone = Instant::now();
    let cloned = vol.clone();
    let clone_us = t_clone.elapsed().as_micros();
    assert_eq!(cloned.dirs.len(), vol.dirs.len());
    // 64 分片 CoW 克隆应远低于 5ms
    assert!(clone_us < 5_000, "DirMap CoW clone 耗时异常: {clone_us}us");

    let cancel = AtomicBool::new(false);
    let view = Arc::new(
        View::build(vec![Arc::new(vol)], &cancel, |_, _, _, b| {
            Ok(Some(vec![true; b.rows.len()]))
        })
        .unwrap(),
    );

    let default_sort = Sort {
        field: SortField::IndexOrder,
        direction: Direction::Asc,
    };

    // 1. 区分大小写 ASCII (memchr::memmem)
    let q_cs = make_search(
        vec![Op::Text {
            field: TextField::Name,
            mode: MatchMode::Contains,
            pattern: "Cargo_".into(),
        }],
        true,
        default_sort,
    );
    let res_cs = search(view.clone(), &q_cs, &cancel).unwrap();
    assert!(!res_cs.hits.is_empty());

    // 2. 默认忽略大小写 ASCII (memchr2 + AsciiFoldMatcher)
    let q_ci = make_search(
        vec![Op::Text {
            field: TextField::Name,
            mode: MatchMode::Contains,
            pattern: "cargo_".into(),
        }],
        false,
        default_sort,
    );
    let res_ci = search(view.clone(), &q_ci, &cancel).unwrap();
    assert_eq!(res_ci.hits.len(), res_cs.hits.len());

    // 3. 视口首 100 行物化无错误
    for i in 0..res_ci.hits.len().min(100) {
        let entry = res_ci.row(i as u64).unwrap();
        assert!(!entry.highlights.is_empty());
    }
}

#[test]
#[ignore = "百万级性能基准测试：请运行 cargo test --release -p rs-index-core --test perf_bench -- --ignored --nocapture"]
fn perf_benchmark_1m_entries() {
    // 20,000 目录 × 50 文件 = 1,000,000 文件 + 20,000 目录
    let t_build = Instant::now();
    let vol = build_synthetic_volume(20_000, 50);
    let build_ms = t_build.elapsed().as_millis();

    let (clone_p50, clone_p95, _) = measure_percentiles(50, || {
        let c = vol.clone();
        c.dirs.len()
    });

    let cancel = AtomicBool::new(false);
    let t_view = Instant::now();
    let view = Arc::new(
        View::build(vec![Arc::new(vol)], &cancel, |_, _, _, b| {
            Ok(Some(vec![true; b.rows.len()]))
        })
        .unwrap(),
    );
    let view_ms = t_view.elapsed().as_millis();

    let idx_sort = Sort {
        field: SortField::IndexOrder,
        direction: Direction::Asc,
    };

    let q_cs = make_search(
        vec![Op::Text {
            field: TextField::Name,
            mode: MatchMode::Contains,
            pattern: "Cargo_".into(),
        }],
        true,
        idx_sort,
    );
    let (cs_p50, cs_p95, cs_hits) = measure_percentiles(15, || {
        search(view.clone(), &q_cs, &cancel).unwrap().hits.len()
    });

    let q_ci = make_search(
        vec![Op::Text {
            field: TextField::Name,
            mode: MatchMode::Contains,
            pattern: "cargo_".into(),
        }],
        false,
        idx_sort,
    );
    let (ci_p50, ci_p95, ci_hits) = measure_percentiles(15, || {
        search(view.clone(), &q_ci, &cancel).unwrap().hits.len()
    });

    let q_ext_size = make_search(
        vec![
            Op::Where(Filter::Extension("pdf".into())),
            Op::Where(Filter::Size(HalfOpen {
                start_inclusive: Some(10 * 1024 * 1024),
                end_exclusive: None,
            })),
            Op::And,
        ],
        false,
        idx_sort,
    );
    let (es_p50, es_p95, es_hits) = measure_percentiles(15, || {
        search(view.clone(), &q_ext_size, &cancel).unwrap().hits.len()
    });

    let q_path = make_search(
        vec![Op::Text {
            field: TextField::FullPath,
            mode: MatchMode::Glob,
            pattern: "*folder_01*report*.pdf".into(),
        }],
        false,
        idx_sort,
    );
    let (fp_p50, fp_p95, fp_hits) = measure_percentiles(10, || {
        search(view.clone(), &q_path, &cancel).unwrap().hits.len()
    });

    let q_sorted = make_search(
        vec![Op::Text {
            field: TextField::Name,
            mode: MatchMode::Contains,
            pattern: "report_".into(),
        }],
        false,
        Sort {
            field: SortField::Modified,
            direction: Direction::Desc,
        },
    );
    let (sort_p50, sort_p95, sort_hits) = measure_percentiles(10, || {
        let r = search(view.clone(), &q_sorted, &cancel).unwrap();
        for i in 0..r.hits.len().min(100) {
            let _ = r.row(i as u64).unwrap();
        }
        r.hits.len()
    });

    println!("=== 1,000,000-Entry Performance Report ===");
    println!("Corpus build: {build_ms} ms | View build: {view_ms} ms");
    println!("DirMap 64-shard CoW clone: P50={clone_p50} us, P95={clone_p95} us");
    println!(
        "ASCII Contains (case-sensitive memchr::memmem): P50={:.2} ms, P95={:.2} ms (hits={cs_hits})",
        cs_p50 as f64 / 1000.0,
        cs_p95 as f64 / 1000.0
    );
    println!(
        "ASCII Contains (default case-insensitive memchr2): P50={:.2} ms, P95={:.2} ms (hits={ci_hits})",
        ci_p50 as f64 / 1000.0,
        ci_p95 as f64 / 1000.0
    );
    println!(
        "Extension(pdf) + Size>=10MB: P50={:.2} ms, P95={:.2} ms (hits={es_hits})",
        es_p50 as f64 / 1000.0,
        es_p95 as f64 / 1000.0
    );
    println!(
        "FullPath Glob (*folder_01*report*.pdf): P50={:.2} ms, P95={:.2} ms (hits={fp_hits})",
        fp_p50 as f64 / 1000.0,
        fp_p95 as f64 / 1000.0
    );
    println!(
        "Modified Desc Sort + 100-row Viewport: P50={:.2} ms, P95={:.2} ms (hits={sort_hits})",
        sort_p50 as f64 / 1000.0,
        sort_p95 as f64 / 1000.0
    );
}
