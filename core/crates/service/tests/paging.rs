use rs_protocol::*;
use rs_service::fetch_page;

fn long_row(i: u64) -> Result<FileEntry, Fault> {
    Ok(FileEntry {
        id: FileId {
            volume: [1; 16],
            frn: i,
        },
        parent_frn: 5,
        kind: EntryKind::File,
        attributes: 0,
        full_path: vec![0x4e00; 32767].try_into().unwrap(),
        name_start: 32766,
        size_bytes: Some(0),
        modified_utc: None,
        highlights: List::default(),
    })
}

#[test]
fn byte_budget_yields_a_short_page_with_an_exact_continuation() {
    let request = FetchPage {
        snapshot: [7; 16],
        offset: 100,
        limit: MAX_PAGE,
    };
    let page = fetch_page(&request, 100_000, long_row).unwrap();
    assert!(!page.rows.is_empty() && page.rows.len() < usize::from(MAX_PAGE));
    assert_eq!(page.next_offset, Some(100 + page.rows.len() as u64));
    let mut bytes = Vec::new();
    wire::write_response(&mut bytes, 42, &Response::Page(page)).unwrap();
    assert!(bytes.len() <= wire::MAX_RESPONSE_BYTES + wire::HEADER_BYTES);
}

#[test]
fn last_and_past_end_pages_do_not_overflow() {
    let request = FetchPage {
        snapshot: [4; 16],
        offset: u64::MAX - 1,
        limit: 512,
    };
    let page = fetch_page(&request, u64::MAX, long_row).unwrap();
    assert_eq!(page.rows.len(), 1);
    assert_eq!(page.next_offset, None);
    let page = fetch_page(
        &FetchPage {
            offset: u64::MAX,
            ..request
        },
        10,
        |_| panic!("越过末尾时不得读取条目"),
    )
    .unwrap();
    assert!(page.rows.is_empty());
    assert_eq!(page.next_offset, None);
}
