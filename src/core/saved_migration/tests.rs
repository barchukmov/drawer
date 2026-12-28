use super::*;

fn map(names: &[&str]) -> Vec<(String, String)> {
    names.iter().enumerate().map(|(i, name)| (name.to_string(), format!("id-{i}"))).collect()
}

const EMPTY: Files<&[u8]> = Files { ini: b"", bias: None, history: None };

fn check(names: &[&str], input: Files<&[u8]>, expected: Files<&[u8]>, missing: Missing) {
    let assignments = map(names);
    let output = migrate(&assignments, input).unwrap();
    assert!(output.files.as_bytes() == expected);
    assert_eq!(output.missing, missing);
    validate(&assignments, input, expected, missing).unwrap();
    let again = migrate(&assignments, expected).unwrap();
    assert!(again.files.as_bytes() == expected);
    assert_eq!(again.missing, missing);
}

#[test]
fn only_the_id_fields_and_both_kinds_of_legacy_rows_change() {
    let input: Files<&[u8]> = Files {
        ini: concat!(
            "\u{feff}saved_text=É=猫\ttext:É=猫\tmore\r\n",
            "; saved_text=É=猫\ttext:É=猫\n",
            "  saved_item = {\"name\":\"two\",\"text\":\" a\\nb \",\"copy\":null}\n",
            "future=text:É=猫\r\n",
            "shortcut = 3,71\ttexts\t text:é=猫  \ttext:É=猫\n",
            "shortcut=2,81\tother\taction:go\ttext:two\r\n",
            "search_shortcut=0,49\tlocal\tcommand:one\ttext:two\n",
            "shortcut_off=text:two\t text:two  \r\n",
            "shortcut_off=other.exe\ttext:É=猫",
        )
        .as_bytes(),
        bias: Some(
            concat!(
                "\u{feff}# text:two\r\n",
                "pin\ttexts\ttext:two\ttext:two\n",
                "bury\ttexts\ttext:É=猫\r\n",
                "nick\ttext:two\ttexts\ttext:two\ttext:two\ttext:two\r\n",
                "nick\talias\ttexts\ttext:two\n",
                "pin\tother\tother:id\ttext:two\n",
                "favorite-folder\ttext:two\n",
                "buried-folder\ttext:two",
            )
            .as_bytes(),
        ),
        history: Some(b"\xef\xbb\xbf007\t\ttext:two\n2\ttext:two\ttext:two\r\n\n1\ttext:two\tother:id"),
    };
    let expected: Files<&[u8]> = Files {
        ini: concat!(
            "\u{feff}; saved_text=É=猫\ttext:É=猫\n",
            "future=text:É=猫\r\n",
            "shortcut = 3,71\ttexts\t saved:id-0  \ttext:É=猫\n",
            "shortcut=2,81\tother\taction:go\ttext:two\r\n",
            "search_shortcut=0,49\tlocal\tcommand:one\ttext:two\n",
            "shortcut_off=text:two\t saved:id-1  \r\n",
            "shortcut_off=other.exe\tsaved:id-0",
        )
        .as_bytes(),
        bias: Some(
            concat!(
                "\u{feff}# text:two\r\n",
                "pin\ttexts\tsaved:id-1\ttext:two\n",
                "bury\ttexts\tsaved:id-0\r\n",
                "nick\ttext:two\ttexts\tsaved:id-1\ttext:two\ttext:two\r\n",
                "nick\talias\ttexts\tsaved:id-1\n",
                "pin\tother\tother:id\ttext:two\n",
                "favorite-folder\ttext:two\n",
                "buried-folder\ttext:two",
            )
            .as_bytes(),
        ),
        history: Some(b"\xef\xbb\xbf007\t\tsaved:id-1\n2\ttext:two\tsaved:id-1\r\n\n1\ttext:two\tother:id"),
    };
    check(&["É=猫", "two"], input, expected, Missing::default());
}

#[test]
fn duplicate_names_keep_their_own_ids_and_lookup_uses_the_first() {
    check(
        &["A", "a", "A"],
        Files {
            ini: b"saved_text=A\tfirst\nsaved_text=a\tsecond\nsaved_text=A\tlast",
            bias: Some(b"pin\ttexts\ttext:a\nbury\ttexts\ttext:A\nnick\tn\ttexts\tsaved:id-2"),
            history: None,
        },
        Files { bias: Some(b"pin\ttexts\tsaved:id-0\nbury\ttexts\tsaved:id-0\nnick\tn\ttexts\tsaved:id-2"), ..EMPTY },
        Missing::default(),
    );
}

#[test]
fn tabs_in_final_fields_and_spaces_in_exact_names_are_data() {
    check(
        &["a\tb", " x "],
        Files {
            ini: concat!(
                "saved_item={\"name\":\"a\\tb\",\"text\":\"x\",\"copy\":null}\n",
                "saved_item={\"name\":\" x \",\"text\":\"y\",\"copy\":null}\n",
                "shortcut_off=app\ttext:a\tb\n",
            )
            .as_bytes(),
            bias: Some(b"pin\ttexts\ttext: x \tTitle\nbury\ttexts\ttext:x"),
            history: Some(b"1\t\ttext:a\tb\n1\t\ttext: x "),
        },
        Files {
            ini: b"shortcut_off=app\tsaved:id-0\n",
            bias: Some(b"pin\ttexts\tsaved:id-1\tTitle\nbury\ttexts\ttext:x"),
            history: Some(b"1\t\tsaved:id-0\n1\t\tsaved:id-1"),
        },
        Missing { bias: 1, ..Missing::default() },
    );
}

#[test]
fn missing_targets_stay_in_place_and_count_per_occurrence() {
    let input: Files<&[u8]> = Files {
        ini: b"shortcut=1,1\ttexts\ttext:old\nshortcut_off=x\ttext:old",
        bias: Some(b"pin\ttexts\ttext:old\nbury\ttexts\ttext:old\nnick\tn\ttexts\ttext:old"),
        history: Some(b"4\t\ttext:old\n1\tq\ttext:old\n2\t\tText:old"),
    };
    check(&[], input, input, Missing { ini: 2, bias: 3, history: 2 });
}

#[test]
fn unrelated_undecodable_bytes_survive() {
    check(
        &["x"],
        Files {
            ini: b"\xff\n;\xfe=text:x\nother=\xfftext:x\nshortcut=3,9\ttexts\ttext:x\t\xfe",
            bias: Some(b"#\xff\nnick\t\xff\ttexts\ttext:x\t\xff\t\xfe"),
            history: Some(b"1\t\xff\ttext:x"),
        },
        Files {
            ini: b"\xff\n;\xfe=text:x\nother=\xfftext:x\nshortcut=3,9\ttexts\tsaved:id-0\t\xfe",
            bias: Some(b"#\xff\nnick\t\xff\ttexts\tsaved:id-0\t\xff\t\xfe"),
            history: Some(b"1\t\xff\tsaved:id-0"),
        },
        Missing::default(),
    );
}

#[test]
fn ambiguous_or_damaged_records_stop_the_whole_operation() {
    for ini in [
        b"shortcut=broken".as_slice(),
        b"shortcut 3,1\ttexts\ttext:x",
        b"shortcut_off",
        b"shortcut=1,0\ttexts\ttext:x",
        b"shortcut=1,1\ttexts\ttext:x\ttitle\textra",
        b"shortcut=1,1\ttexts\ttext:\xff",
        b"shortcut_off=x\t\xff",
        b"shortcut_off=x\ttext:",
        b"shortcut_off=\ttext:x",
        b"shortcut_off=x",
        b"search_shortcut=1,1\ttexts\ttext:x",
        b"dictation_shortcut=1,1\ttexts\ttext:x",
        b"clipboard_shortcut=1,1\ttexts\tsaved:id-0",
        b"shor\xffcut=1,1\ttexts\ttext:x",
        b"saved_item={",
        b"saved_item={\"name\":\"x\",\"text\":\"\",\"copy\":42}",
        b"saved_text=x",
        b"saved_text=x\t\xff",
        b"saved_text=\tcontent",
    ] {
        assert_eq!(migrate(&map(&["x"]), Files { ini, ..EMPTY }).err(), Some(Error::Damaged(File::Ini, 1)));
    }
    let hidden = Files { ini: b"saved_text=x\tfirst\n\xef\xbb\xbfshortcut_off=x\ttext:x".as_slice(), ..EMPTY };
    assert_eq!(migrate(&map(&["x"]), hidden).err(), Some(Error::Damaged(File::Ini, 2)));
    for bias in [
        b"".as_slice(),
        b"  \n",
        b"# drawer sea",
        b"pin\ttexts",
        b"pin\t\ttext:x",
        b"bury\ttexts\t\xff",
        b"nick\tname\ttexts\ttext:x\tx\ty\tz",
        b"unknown\ttexts\ttext:x",
        b"favorite-folder\ttext:x\tmore",
        b"pin\ttexts\ttext:x\0",
    ] {
        assert_eq!(migrate(&[], Files { bias: Some(bias), ..EMPTY }).err(), Some(Error::Damaged(File::Bias, 1)));
    }
    for history in
        [b"x\t\ttext:x".as_slice(), b"4294967296\t\ttext:x", b"3\tq", b"2\tq\t", b"1\t\0\ttext:x", b"1\tq\ttext:\xff", b"2\t\ttext:x\r3\t\ttext:y"]
    {
        assert_eq!(migrate(&[], Files { history: Some(history), ..EMPTY }).err(), Some(Error::Damaged(File::History, 1)));
    }
}

#[test]
fn malformed_or_mismatched_map_cannot_remove_rows() {
    for id in ["", "bad\nid", " bad", "bad\tid", "bad\0id"] {
        assert_eq!(migrate(&[("x".into(), id.into())], EMPTY).err(), Some(Error::InvalidAssignment(1)));
    }
    let mut assignments = map(&["a", "b"]);
    let input: Files<&[u8]> = Files { ini: b"saved_text=a\tone\nsaved_text=b\ttwo", ..EMPTY };
    assert_eq!(migrate(&assignments[..1], input).err(), Some(Error::WrongMap));
    assert_eq!(migrate(&assignments, Files { ini: b"saved_text=a\tone", ..EMPTY }).err(), Some(Error::WrongMap));
    assignments.reverse();
    assert_eq!(migrate(&assignments, input).err(), Some(Error::WrongMap));
    assignments[0].1 = assignments[1].1.clone();
    assert_eq!(migrate(&assignments, input).err(), Some(Error::InvalidAssignment(2)));
}

#[test]
fn collisions_are_errors_instead_of_losing_counts_or_bindings() {
    let assignments = map(&["a", "A"]);
    for history in [b"1\t\ttext:a\n2\t\ttext:A".as_slice(), b"1\tq\tsaved:id-0\n2\tq\ttext:A", b"1\t\ttext:a\n2\t\ttext:a"] {
        assert_eq!(migrate(&assignments, Files { history: Some(history), ..EMPTY }).err(), Some(Error::Collision(File::History, 2)));
    }
    for ini in
        [b"shortcut=1,1\ttexts\ttext:a\nshortcut=1,2\ttexts\ttext:A".as_slice(), b"shortcut=1,1\tother\taction:go\nshortcut=1,1\ttexts\ttext:a"]
    {
        assert_eq!(migrate(&assignments, Files { ini, ..EMPTY }).err(), Some(Error::Collision(File::Ini, 2)));
    }
}

#[test]
fn verification_checks_unrelated_bytes_targets_missing_identity_and_file_presence() {
    let assignments = map(&["a", "b"]);
    let backup: Files<&[u8]> =
        Files { ini: b"; preserved\nshortcut_off=x\ttext:a", bias: Some(b"pin\ttexts\ttext:gone"), history: Some(b"2\t\ttext:a") };
    let output = migrate(&assignments, backup).unwrap();
    let actual = output.files.as_bytes();
    let verify = |files| validate(&assignments, backup, files, output.missing);
    assert_eq!(verify(Files { ini: b"; edited\nshortcut_off=x\tsaved:id-0", ..actual }), Err(Error::Changed(File::Ini)));
    assert_eq!(verify(Files { bias: Some(b"pin\ttexts\ttext:other"), ..actual }), Err(Error::Changed(File::Bias)));
    assert_eq!(verify(Files { history: Some(b"2\t\tsaved:id-1"), ..actual }), Err(Error::Changed(File::History)));
    assert_eq!(verify(Files { history: None, ..actual }), Err(Error::Changed(File::History)));
    assert_eq!(validate(&assignments, backup, actual, Missing::default()), Err(Error::WrongMissingCount));
    assert_eq!(migrate(&assignments, Files { history: Some(b"1\t\tsaved:unknown"), ..EMPTY }).err(), Some(Error::UnknownId(File::History, 1)));
    check(&[], EMPTY, EMPTY, Missing::default());
    let present: Files<&[u8]> = Files { history: Some(b""), ..EMPTY };
    assert_eq!(validate(&[], EMPTY, present, Missing::default()), Err(Error::Changed(File::History)));
}

#[test]
fn history_is_never_pruned() {
    let prefix = (0..5100).map(|i| format!("1\t\tother:{i}\n")).collect::<String>();
    check(
        &["last"],
        Files { history: Some(format!("{prefix}9\t\ttext:last").as_bytes()), ..EMPTY },
        Files { history: Some(format!("{prefix}9\t\tsaved:id-0").as_bytes()), ..EMPTY },
        Missing::default(),
    );
}
