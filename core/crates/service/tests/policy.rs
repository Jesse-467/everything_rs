use rs_index_core::{Checkpoint, JournalState, VolumeIdentity};
use rs_protocol::ErrorCode;
use rs_service::*;

#[test]
fn no_journal_and_changed_journal_take_distinct_read_only_paths() {
    let v = VolumeIdentity {
        guid: [2; 16],
        serial: 3,
        root_frn: 5,
    };
    let c = Checkpoint {
        volume: v,
        journal_id: 9,
        next_usn: 30,
    };
    let j = JournalState {
        id: 9,
        first: 10,
        lowest_valid: 10,
        next: 40,
    };
    assert_eq!(startup(v, None, Some(c)), Startup::JournalUnavailable);
    assert_eq!(startup(v, Some(j), None), Startup::EnumerateMft);
    assert_eq!(
        startup(v, Some(j), Some(c)),
        Startup::Replay { next_usn: 30 }
    );
    assert_eq!(
        startup(v, Some(JournalState { id: 10, ..j }), Some(c)),
        Startup::EnumerateMft
    );
}

#[test]
fn handshake_and_interactive_pipe_mask() {
    assert_eq!(negotiate(1, 2).unwrap().version, 1);
    assert_eq!(
        negotiate(2, 4).unwrap_err().code,
        ErrorCode::VERSION_MISMATCH
    );
    assert_eq!(negotiate(2, 1).unwrap_err().code, ErrorCode::BAD_REQUEST);
    assert_eq!(CLIENT_PIPE_ACCESS & 4, 0);
    assert_eq!(CLIENT_PIPE_ACCESS & 3, 3);
    assert!(PRODUCTION_PIPE_SDDL.contains(&format!("0x{CLIENT_PIPE_ACCESS:08x};;;IU")));
}
