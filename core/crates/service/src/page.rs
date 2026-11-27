use rs_protocol::{wire, ErrorCode, Fault, FetchPage, FileEntry, Page, MAX_PAGE};

/// 响应变体、快照编号、起点、行数以及可选续读位置最多占用这些字节。
const PAGE_ENVELOPE_MAX: usize = 1 + 16 + 10 + 2 + 1 + 10;

/// 调用方先验证快照所有权和权限代，再按固定结果顺序提供已授权的行。
/// 行读取失败时整页作废，不会把撤权后的部分结果发给客户端。
pub fn fetch_page(
    request: &FetchPage,
    total: u64,
    mut visible_row: impl FnMut(u64) -> Result<FileEntry, Fault>,
) -> Result<Page, Fault> {
    if !(1..=MAX_PAGE).contains(&request.limit) {
        return Err(Fault::new(
            ErrorCode::INVALID_PAGE,
            "page limit out of range",
        ));
    }
    let count = total
        .saturating_sub(request.offset)
        .min(u64::from(request.limit));
    let mut remaining = wire::MAX_RESPONSE_BYTES - PAGE_ENVELOPE_MAX;
    let mut rows = Vec::with_capacity(count as usize);
    for i in 0..count {
        let row = visible_row(request.offset + i)?;
        let size = wire::encoded_size(&row)
            .map_err(|_| Fault::new(ErrorCode::INTERNAL, "row encoding failed"))?;
        if size > remaining {
            if rows.is_empty() {
                return Err(Fault::new(
                    ErrorCode::RESOURCE_LIMIT,
                    "row exceeds page budget",
                ));
            }
            break;
        }
        remaining -= size;
        rows.push(row);
    }
    let next = request.offset + rows.len() as u64;
    Ok(Page {
        snapshot: request.snapshot,
        offset: request.offset,
        rows: rows
            .try_into()
            .map_err(|_| Fault::new(ErrorCode::INVALID_PAGE, "too many rows"))?,
        next_offset: (next < total).then_some(next),
    })
}
