//! 服务端安全与完整性测试套件：
//! - 命名管道 SDDL 最小权限与抗劫持校验（禁止普通用户创建管道实例、禁止匿名/Everyone）；
//! - RSDB v2 持久化完整性校验（正常落盘往返、魔数损坏、版本不匹配、截断、载荷单比特翻转 CRC32 检出）；
//! - Telemetry 百分位延迟统计与快照 JSON 落盘/读取校验。

use rs_service::{
    persist::{self, PersistedItem, PersistedVolume},
    telemetry::{LatencyWindow, Telemetry},
    CLIENT_PIPE_ACCESS, PRODUCTION_PIPE_SDDL,
};
use std::{
    fs,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

fn unique_temp_path(tag: &str, ext: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "rs_service_{tag}_{}_{nanos}.{ext}",
        std::process::id()
    ))
}

fn sample_volume() -> PersistedVolume {
    PersistedVolume {
        id: [0x42; 16],
        root: 5,
        journal_id: 998877,
        next_usn: 123_456,
        dirs: vec![(
            5,
            vec![PersistedItem {
                frn: 100,
                name: "audit_test.rs".encode_utf16().collect(),
                attributes: 0,
                size: Some(4096),
                modified: Some(133_000_000_000_000_000),
            }],
        )],
    }
}

#[test]
fn pipe_sddl_enforces_least_privilege_and_blocks_instance_hijacking() {
    // 1. 必须是 SYSTEM 所有者且受保护 DACL (D:P)
    assert!(PRODUCTION_PIPE_SDDL.starts_with("O:SYG:SYD:P"));
    // 2. 仅允许 SY 完全控制，IU 仅允许精确数据掩码 0x00120083
    assert!(PRODUCTION_PIPE_SDDL.contains("(A;;GA;;;SY)"));
    assert!(PRODUCTION_PIPE_SDDL.contains(&format!("(A;;0x{CLIENT_PIPE_ACCESS:08x};;;IU)")));
    // 3. 绝不包含 FILE_CREATE_PIPE_INSTANCE (0x4) 与 GENERIC_WRITE (0x40000000)
    assert_eq!(CLIENT_PIPE_ACCESS & 0x0000_0004, 0);
    assert_eq!(CLIENT_PIPE_ACCESS & 0x4000_0000, 0);
    // 4. 绝不授予 Everyone (WD) 或 Anonymous (AN) 任何访问权
    assert!(!PRODUCTION_PIPE_SDDL.contains(";;;WD)"));
    assert!(!PRODUCTION_PIPE_SDDL.contains(";;;AN)"));
}

#[test]
fn rsdb_v2_roundtrip_and_corruption_detection() {
    let path = unique_temp_path("rsdb_audit", "db");

    // 1. 正常保存 + 校验 + 加载往返
    persist::save_all(&path, vec![sample_volume()]).unwrap();
    let info = persist::inspect_db(&path);
    assert!(info.exists);
    assert_eq!(info.version, Some(2));
    assert!(info.crc_valid);
    assert_eq!(info.volume_count, 1);
    assert!(info.error.is_none());

    let loaded = persist::load_all(&path);
    assert_eq!(loaded.len(), 1);
    let vol = &loaded[&[0x42; 16]];
    assert_eq!(vol.journal_id, 998877);
    assert_eq!(vol.next_usn, 123_456);

    let orig_bytes = fs::read(&path).unwrap();

    // 2. 载荷任意单比特翻转必须被 CRC32 检出并安全拒绝
    let mut bitflip = orig_bytes.clone();
    let last = bitflip.len() - 1;
    bitflip[last] ^= 0x01;
    fs::write(&path, &bitflip).unwrap();
    let bad_crc = persist::inspect_db(&path);
    assert!(!bad_crc.crc_valid);
    assert!(bad_crc.error.as_deref().unwrap_or("").contains("CRC32"));
    assert!(persist::load_all(&path).is_empty());

    // 3. 版本号篡改必须被拒绝
    let mut bad_ver = orig_bytes.clone();
    bad_ver[4..8].copy_from_slice(&99u32.to_le_bytes());
    fs::write(&path, &bad_ver).unwrap();
    let ver_info = persist::inspect_db(&path);
    assert_eq!(ver_info.version, Some(99));
    assert!(!ver_info.crc_valid);
    assert!(persist::load_all(&path).is_empty());

    // 4. 截断文件与坏魔数必须安全返回空表（不 panic）
    fs::write(&path, b"BAD!").unwrap();
    assert!(!persist::inspect_db(&path).crc_valid);
    assert!(persist::load_all(&path).is_empty());

    let _ = fs::remove_file(&path);
}

#[test]
fn telemetry_percentiles_and_snapshot_persistence() {
    let mut win = LatencyWindow::default();
    assert!(win.is_empty());
    assert_eq!(win.percentile(0.5), 0);

    for v in 1..=100u64 {
        win.record(v * 10);
    }
    assert_eq!(win.len(), 100);
    assert!((490..=510).contains(&win.percentile(0.50)));
    assert!((940..=960).contains(&win.percentile(0.95)));

    let tel = Telemetry::default();
    tel.record_search(Duration::from_micros(1200), true, false);
    tel.record_search(Duration::from_micros(4800), false, true);
    tel.record_view_cache(true);
    tel.record_view_cache(true);
    tel.record_view_cache(false);
    tel.record_visibility_enum(Duration::from_micros(300));
    tel.update_volume(r"C:\", |v| {
        v.phase = "Ready".to_owned();
        v.dir_count = 12_345;
        v.enumerate_ms = 80;
        v.hydrate_ms = 420;
    });

    let snap = tel.snapshot();
    assert_eq!(snap.search_total, 2);
    assert_eq!(snap.search_cancelled, 1);
    assert_eq!(snap.view_cache_hits, 2);
    assert_eq!(snap.view_cache_misses, 1);
    assert!((snap.view_cache_hit_rate - (2.0 / 3.0)).abs() < 1e-6);
    assert_eq!(snap.volumes.len(), 1);

    let path = unique_temp_path("telemetry", "json");
    tel.save_to_file(&path).unwrap();
    let loaded = Telemetry::load_from_file(&path).unwrap();
    assert_eq!(loaded.search_total, 2);
    assert_eq!(loaded.volumes[0].dir_count, 12_345);
    let _ = fs::remove_file(&path);
}
