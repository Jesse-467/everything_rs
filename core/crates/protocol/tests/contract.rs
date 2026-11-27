use rs_protocol::{wire::*, *};
use std::io::{self, Read};

const HELLO: [u8; 19] = [
    0x52, 0x53, 0x49, 0x50, 3, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1,
];

fn search(ops: Vec<Op>) -> Search {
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
fn golden_bootstrap_frame() {
    let message = Request::Hello { min: 1, max: 1 };
    let mut bytes = Vec::new();
    write_request(&mut bytes, 1, &message).unwrap();
    assert_eq!(bytes, HELLO);
    assert_eq!(read_request(&mut &HELLO[..]).unwrap(), (1, message));
}

#[test]
fn golden_search_fetch_and_fault_payloads() {
    let q = Request::Search(search(vec![Op::Where(Filter::Extension("pdf".into()))]));
    let mut frame = Vec::new();
    write_request(&mut frame, 7, &q).unwrap();
    assert_eq!(
        &frame[HEADER_BYTES..],
        &[1, 0, 1, 1, 0, 3, b'p', b'd', b'f', 0, 0, 0, 0]
    );

    let request = Request::FetchPage(FetchPage {
        snapshot: [0x71; 16],
        offset: 40_000,
        limit: 2,
    });
    let mut frame = Vec::new();
    write_request(&mut frame, 8, &request).unwrap();
    let mut expected = vec![2];
    expected.extend([0x71; 16]);
    expected.extend([0xc0, 0xb8, 0x02, 2]);
    assert_eq!(&frame[HEADER_BYTES..], expected);

    let mut frame = Vec::new();
    write_response(
        &mut frame,
        8,
        &Response::Error(Fault::new(ErrorCode::SNAPSHOT_EXPIRED, "")),
    )
    .unwrap();
    assert_eq!(&frame[HEADER_BYTES..], &[5, 7, 0, 0, 0]);
}

struct Chunked<'a>(&'a [u8]);

impl Read for Chunked<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = buf.len().min(2);
        self.0.read(&mut buf[..count])
    }
}

#[test]
fn fragmented_and_adjacent_frames_remain_distinct() {
    let mut input = HELLO.to_vec();
    write_request(&mut input, 2, &Request::Status).unwrap();
    let mut stream = Chunked(&input);
    assert_eq!(read_request(&mut stream).unwrap().0, 1);
    assert_eq!(read_request(&mut stream).unwrap(), (2, Request::Status));
}

#[test]
fn bad_lengths_truncation_and_trailing_data_are_rejected() {
    let mut huge = HELLO;
    huge[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(
        read_request(&mut &huge[..16]).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    assert_eq!(
        read_request(&mut &HELLO[..18]).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
    let mut junk = HELLO.to_vec();
    junk[4] = 4;
    junk.push(0);
    assert!(read_request(&mut junk.as_slice()).is_err());
}

#[test]
fn excessive_wire_collection_is_rejected_during_decode() {
    let encoded = postcard::to_allocvec(&vec![7_u8; 3]).unwrap();
    assert!(postcard::from_bytes::<List<u8, 2>>(&encoded).is_err());
}

#[test]
fn gui_expression_and_page_validation() {
    let ext = Op::Where(Filter::Extension("pdf".into()));
    let size = Op::Where(Filter::Size(HalfOpen {
        start_inclusive: Some(1024),
        end_exclusive: None,
    }));
    let query = search(vec![ext.clone(), size, Op::Not, Op::And]);
    assert!(query.validate().is_ok());
    assert!(search(vec![]).validate().is_ok());
    assert!(search(vec![ext.clone(), ext]).validate().is_err());
    assert_eq!(
        search(vec![Op::Not]).validate().unwrap_err().op_index,
        Some(0)
    );
    let invalid = Request::FetchPage(FetchPage {
        snapshot: [1; 16],
        offset: 0,
        limit: MAX_PAGE + 1,
    });
    assert_eq!(
        invalid.validate().unwrap_err().code,
        ErrorCode::INVALID_PAGE
    );
    let request = Request::Search(query);
    let mut encoded = Vec::new();
    write_request(&mut encoded, 2, &request).unwrap();
    assert_eq!(read_request(&mut encoded.as_slice()).unwrap(), (2, request));
}

#[test]
fn viewport_preserves_non_bmp_and_unpaired_utf16() {
    let mut path: Vec<u16> = "C:\\😀".encode_utf16().collect();
    path.push(0xd800);
    let row = FileEntry {
        id: FileId {
            volume: [3; 16],
            frn: 0x1000000000007,
        },
        parent_frn: 5,
        kind: EntryKind::File,
        attributes: 0,
        full_path: path.try_into().unwrap(),
        name_start: 3,
        size_bytes: Some(0),
        modified_utc: None,
        highlights: vec![Highlight {
            field: TextField::Name,
            start_u16: 0,
            end_u16: 2,
        }]
        .try_into()
        .unwrap(),
    };
    let packet = Response::Page(Page {
        snapshot: [4; 16],
        offset: 200,
        rows: vec![row].try_into().unwrap(),
        next_offset: Some(201),
    });
    let mut bytes = Vec::new();
    write_response(&mut bytes, 3, &packet).unwrap();
    assert_eq!(read_response(&mut bytes.as_slice()).unwrap(), (3, packet));
}
