use rs_index_core::*;

#[test]
fn slab_transition_preserves_both_encodings() {
    let mut arena = NameArena::default();
    let ascii = vec![u16::from(b'x'); 255];
    for _ in 0..257 {
        let name = arena.append(&ascii).unwrap();
        assert_eq!(arena.bytes(name).unwrap().len(), 255);
    }
    let odd_utf16 = [0x6587, 0xd83d, 0xde00, 0xd800];
    let name = arena.append(&odd_utf16).unwrap();
    assert_eq!(name.pos, 65536);
    let mut out = Vec::new();
    arena.append_wide(name, &mut out).unwrap();
    assert_eq!(out, odd_utf16);
    assert_eq!(
        arena.bytes(NameRef {
            pos: u32::MAX,
            ..name
        }),
        Err(NameError::InvalidReference)
    );
}

#[test]
fn journal_resume_includes_head_and_end_but_rejects_gaps_and_other_volumes() {
    let volume = VolumeIdentity {
        guid: [7; 16],
        serial: 17,
        root_frn: 5,
    };
    let state = JournalState {
        id: 99,
        first: 10,
        lowest_valid: 15,
        next: 20,
    };
    let c = Checkpoint {
        volume,
        journal_id: 99,
        next_usn: 15,
    };
    assert!(c.can_resume(volume, state));
    assert!(Checkpoint { next_usn: 20, ..c }.can_resume(volume, state));
    assert!(!Checkpoint { next_usn: 14, ..c }.can_resume(volume, state));
    assert!(!Checkpoint { next_usn: 21, ..c }.can_resume(volume, state));
    assert!(!c.can_resume(volume, JournalState { id: 100, ..state }));
    assert!(!c.can_resume(
        VolumeIdentity {
            serial: 18,
            ..volume
        },
        state
    ));
}
