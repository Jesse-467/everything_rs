//! 内存联调示例。模拟目录包含十万份 PDF 报告，滚动时只生成视口请求的行。
use rs_sdk::{protocol::*, receive};
use std::io;

const SNAPSHOT: SnapshotId = [0x71; 16];
const TOTAL: u64 = 100_000;

fn fixture_query() -> Request {
    Request::Search(Search {
        volumes: VolumeIds::default(),
        program: vec![
            Op::Text {
                field: TextField::Name,
                mode: MatchMode::Contains,
                pattern: "report".into(),
            },
            Op::Where(Filter::Extension("pdf".into())),
            Op::And,
        ]
        .try_into()
        .unwrap(),
        case_sensitive: false,
        sort: Sort {
            field: SortField::IndexOrder,
            direction: Direction::Asc,
        },
        duplicates: Duplicates::Off,
    })
}

fn fixture_row(i: u64) -> FileEntry {
    let root = "T:\\Reports\\";
    let wide: Vec<u16> = format!("{root}report-{i:05}.pdf").encode_utf16().collect();
    FileEntry {
        id: FileId {
            volume: [8; 16],
            frn: i + 100,
        },
        parent_frn: 11,
        kind: EntryKind::File,
        attributes: 0x20,
        full_path: wide.try_into().unwrap(),
        name_start: root.encode_utf16().count() as u32,
        size_bytes: Some(1024),
        modified_utc: None,
        highlights: vec![Highlight {
            field: TextField::Name,
            start_u16: 0,
            end_u16: 6,
        }]
        .try_into()
        .unwrap(),
    }
}

fn fixture(request: Request) -> Response {
    match request {
        Request::Hello { min: 1, max: 1 } => Response::Welcome(Welcome {
            version: VERSION,
            max_page: MAX_PAGE,
            max_response_bytes: wire::MAX_RESPONSE_BYTES as u32,
            snapshot_idle_ms: SNAPSHOT_IDLE_MS,
        }),
        q if q == fixture_query() => Response::SearchReady(SearchReady {
            snapshot: SNAPSHOT,
            generation: 7,
            total: TOTAL,
            incomplete_volumes: VolumeIds::default(),
        }),
        Request::FetchPage(p) if p.snapshot == SNAPSHOT => {
            let end = p.offset.saturating_add(u64::from(p.limit)).min(TOTAL);
            let rows = (p.offset..end)
                .map(fixture_row)
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            Response::Page(Page {
                snapshot: SNAPSHOT,
                offset: p.offset,
                rows,
                next_offset: (end < TOTAL).then_some(end),
            })
        }
        Request::Release { snapshot: SNAPSHOT } => Response::Ack,
        _ => Response::Error(Fault::new(
            ErrorCode::BAD_REQUEST,
            "request outside the fixture transcript",
        )),
    }
}

fn exchange(id: RequestId, request: Request) -> io::Result<Response> {
    request.validate().expect("示例请求应符合协议");
    let mut packet = Vec::new();
    wire::write_request(&mut packet, id, &request)?;
    let (received_id, request) = wire::read_request(&mut packet.as_slice())?;
    let mut reply = Vec::new();
    wire::write_response(&mut reply, received_id, &fixture(request))?;
    let (reply_id, response) = receive(&mut reply.as_slice())?;
    assert_eq!(id, reply_id);
    Ok(response)
}

fn main() -> io::Result<()> {
    assert!(matches!(
        exchange(1, Request::Hello { min: 1, max: 1 })?,
        Response::Welcome(_)
    ));
    let Response::SearchReady(ready) = exchange(2, fixture_query())? else {
        panic!("应返回搜索快照")
    };
    // 收到快照后，按虚拟列表的当前位置请求两行。
    let request = Request::FetchPage(FetchPage {
        snapshot: ready.snapshot,
        offset: 40_000,
        limit: 2,
    });
    let Response::Page(page) = exchange(3, request)? else {
        panic!("应返回视口数据")
    };
    println!(
        "total={} offset={} rows={}",
        ready.total,
        page.offset,
        page.rows.len()
    );
    for row in page.rows.iter() {
        println!("{}", String::from_utf16_lossy(&row.full_path));
    }
    assert_eq!(
        exchange(
            4,
            Request::Release {
                snapshot: ready.snapshot
            }
        )?,
        Response::Ack
    );
    Ok(())
}
