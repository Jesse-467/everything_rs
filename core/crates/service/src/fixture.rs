//! 集成测试从已有目录读取真实元数据，以独立管道名运行，无需管理员权限。
use crate::{catalog::Catalog, server, storage};
use rs_index_core::{join_wide, Volume};
use std::{collections::HashMap, io, os::windows::ffi::OsStrExt, path::Path, sync::Arc};
pub async fn serve_test_directory(
    name: &str,
    root: &Path,
    stop: impl std::future::Future<Output = ()>,
) -> io::Result<()> {
    if !name.starts_with(r"\\.\pipe\RsIndex.test.") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "测试需要独立管道名",
        ));
    }
    let loc = storage::fixture_location(root.as_os_str().encode_wide().collect())?;
    let mut vol = Volume {
        id: loc.id,
        root: loc.root,
        mount: loc.mount.clone(),
        dirs: HashMap::new(),
    };
    let mut todo = vec![(loc.mount.clone(), loc.root)];
    while let Some((path, id)) = todo.pop() {
        let b = storage::directory_at(&path, &loc, id, None)?;
        for (i, r) in b.rows.iter().enumerate() {
            if r.directory() && !r.reparse() {
                todo.push((join_wide(path.clone(), &b.name(i)), r.frn))
            }
        }
        vol.dirs.insert(id, Arc::new(b));
    }
    server::serve(name, Catalog::fixture(loc, vol), true, stop).await
}
