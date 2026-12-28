use super::*;

fn map(names: &[&str]) -> Vec<(String, String)> {
    names.iter().enumerate().map(|(i, name)| (name.to_string(), format!("id-{i}"))).collect()
}

// A first move, unless a test says otherwise.
fn migrate(assignments: &[(String, String)], input: Files<&[u8]>) -> Result<Migration, Error> {
    super::migrate(assignments, None, input)
}

fn validate(assignments: &[(String, String)], backup: Files<&[u8]>, actual: Files<&[u8]>, missing: Missing) -> Result<(), Error> {
    super::validate(assignments, None, backup, actual, missing)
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
            history: Some(b"1\t\ttext:A\n2\t\ttext:a\n4\tq\ttext:a\n8\tq\ttext:A\n3\t\tsaved:id-1"),
        },
        Files {
            ini: b"",
            bias: Some(b"pin\ttexts\tsaved:id-0\nbury\ttexts\tsaved:id-0\nnick\tn\ttexts\tsaved:id-2"),
            history: Some(b"3\t\tsaved:id-0\n12\tq\tsaved:id-0\n3\t\tsaved:id-1"),
        },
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
            ini: b"saved_text=x\tone\n\xff\n;\xfe=text:x\nother=\xfftext:x\nshortcut=3,9\ttexts\ttext:x\t\xfe",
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
        b"saved_text=x\t\xff",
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
    for history in [b"x\t\ttext:x".as_slice(), b"4294967296\t\ttext:x", b"3\tq", b"2\tq\t", b"1\t\0\ttext:x", b"1\tq\ttext:\xff", b"2\t\ttext:x\r3\t\ttext:y"] {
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
fn case_only_rename_combines_totals_and_each_query_at_the_first_occurrence() {
    check(
        &["Address"],
        Files {
            ini: b"saved_text=Address\tone",
            history: Some(
                concat!(
                    "\u{feff}5\t\ttext:address\r\n",
                    "9\ta\ttext:Address\n",
                    "003\tA\ttext:address\r\n",
                    "007\t\tother:id\n",
                    "1\t\ttext:Address\n",
                    "4294967294\tb\ttext:address\r\n",
                    "2\ta\ttext:address\r\n",
                    "3\tb\ttext:Address",
                )
                .as_bytes(),
            ),
            ..EMPTY
        },
        Files {
            history: Some(b"\xef\xbb\xbf6\t\tsaved:id-0\r\n11\ta\tsaved:id-0\n003\tA\tsaved:id-0\r\n007\t\tother:id\n4294967295\tb\tsaved:id-0\r\n"),
            ..EMPTY
        },
        Missing::default(),
    );
}

#[test]
fn only_history_groups_with_a_rewrite_are_merged() {
    check(
        &["a"],
        Files {
            ini: b"saved_text=a\tone",
            history: Some(
                concat!(
                    "1\tq\tsaved:id-0\n2\tq\tsaved:id-0\n3\tq\ttext:A\n",
                    "4\t\ttext:a\n5\t\ttext:a\n6\t\tsaved:id-0\n",
                    "07\tx\tsaved:id-0\n8\tx\tsaved:id-0\n",
                    "1\t\ttext:gone\n2\t\ttext:gone",
                )
                .as_bytes(),
            ),
            ..EMPTY
        },
        Files { history: Some(b"6\tq\tsaved:id-0\n15\t\tsaved:id-0\n07\tx\tsaved:id-0\n8\tx\tsaved:id-0\n1\t\ttext:gone\n2\t\ttext:gone"), ..EMPTY },
        Missing { history: 2, ..Missing::default() },
    );
}

#[test]
fn identical_pins_and_buries_keep_the_first_without_losing_titles_or_nicknames() {
    check(
        &["a"],
        Files {
            ini: b"saved_text=a\tone",
            bias: Some(
                concat!(
                    "pin\ttexts\ttext:A\tTitle\r\n",
                    "bury\ttexts\tsaved:id-0\n",
                    "pin\ttexts\ttext:a\tTitle\n",
                    "pin\ttexts\ttext:a\tOther\n",
                    "pin\tother\ttext:a\tTitle\n",
                    "nick\tn\ttexts\ttext:A\nnick\tm\ttexts\ttext:a\n",
                    "pin\tother\tother:id\npin\tother\tother:id\n",
                    "bury\ttexts\ttext:A",
                )
                .as_bytes(),
            ),
            ..EMPTY
        },
        Files {
            bias: Some(
                concat!(
                    "pin\ttexts\tsaved:id-0\tTitle\r\n",
                    "bury\ttexts\tsaved:id-0\n",
                    "pin\ttexts\tsaved:id-0\tOther\n",
                    "pin\tother\tsaved:id-0\tTitle\n",
                    "nick\tn\ttexts\tsaved:id-0\nnick\tm\ttexts\tsaved:id-0\n",
                    "pin\tother\tother:id\npin\tother\tother:id\n",
                )
                .as_bytes(),
            ),
            ..EMPTY
        },
        Missing::default(),
    );
}

#[test]
fn duplicate_shortcut_keys_and_targets_keep_every_binding() {
    check(
        &["a"],
        Files {
            ini: concat!(
                "saved_text=a\tone\n",
                "shortcut=1,1\tother\taction:go\nshortcut=1,1\tother\taction:run\n",
                "shortcut=1,2\ttexts\ttext:a\r\nshortcut=1,2\ttexts\ttext:A\nshortcut=1,3\ttexts\ttext:A",
            )
            .as_bytes(),
            ..EMPTY
        },
        Files {
            ini: concat!(
                "shortcut=1,1\tother\taction:go\nshortcut=1,1\tother\taction:run\n",
                "shortcut=1,2\ttexts\tsaved:id-0\r\nshortcut=1,2\ttexts\tsaved:id-0\nshortcut=1,3\ttexts\tsaved:id-0",
            )
            .as_bytes(),
            ..EMPTY
        },
        Missing::default(),
    );
}

#[test]
fn empty_payloads_and_unknown_lines_follow_the_settings_reader() {
    check(
        &["a", "b", "c", "d"],
        Files {
            ini: concat!(
                "saved_text=\r\nsaved_text=  \n",
                "saved_text=a\n",
                "future text:a saved:something\r\n",
                "saved_item={\"name\":\"b\"}\n",
                "saved_item={\"name\":\"c\",\"copy\":null}\n",
                "saved_item={\"name\":\"d\",\"text\":\"value\"}\n",
                "shortcut_off=app\ttext:a",
            )
            .as_bytes(),
            ..EMPTY
        },
        Files { ini: b"saved_text=\r\nsaved_text=  \nfuture text:a saved:something\r\nshortcut_off=app\tsaved:id-0", ..EMPTY },
        Missing::default(),
    );
}

#[test]
fn settings_trims_before_splitting_and_accepts_explicit_copy_defaults() {
    check(
        &["Notes", "content", "copy"],
        Files {
            ini: concat!(
                "saved_text=\tNotes\tbody\n",
                "saved_text=\tcontent\n",
                r#"saved_item={"name":"copy","text":"one","copy":{"id":"1","kind":"text","time":1,"app":"","pinned":false,"#,
                r#""text":"one","long":false,"chars":3,"files":[],"w":0,"h":0,"bytes":3,"hash":0,"hash_v":1}}"#,
                "\nshortcut_off=app\ttext:Notes\nshortcut_off=app\ttext:copy",
            )
            .as_bytes(),
            ..EMPTY
        },
        Files { ini: b"shortcut_off=app\tsaved:id-0\nshortcut_off=app\tsaved:id-2", ..EMPTY },
        Missing::default(),
    );
}

#[test]
fn validation_requires_every_legacy_row_in_the_backup_even_when_retry_is_a_no_op() {
    let assignments = map(&["a", "b"]);
    let actual = Files { ini: b"saved_text=\nshortcut_off=x\tsaved:id-0".as_slice(), ..EMPTY };
    assert!(migrate(&assignments, actual).unwrap().files.as_bytes() == actual);
    for ini in [b"saved_text=\nshortcut_off=x\ttext:a".as_slice(), b"saved_text=a\nsaved_text=\nshortcut_off=x\ttext:a", actual.ini] {
        assert_eq!(validate(&assignments, Files { ini, ..EMPTY }, actual, Missing::default()), Err(Error::WrongMap));
    }
}

#[test]
fn verification_checks_unrelated_bytes_targets_missing_identity_and_file_presence() {
    let assignments = map(&["a", "b"]);
    let backup: Files<&[u8]> = Files {
        ini: b"saved_text=a\tone\nsaved_text=b\ttwo\n; preserved\nshortcut_off=x\ttext:a",
        bias: Some(b"pin\ttexts\ttext:gone"),
        history: Some(b"2\t\ttext:a"),
    };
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
        Files { ini: b"saved_text=last\tone", history: Some(format!("{prefix}9\t\ttext:last").as_bytes()), ..EMPTY },
        Files { history: Some(format!("{prefix}9\t\tsaved:id-0").as_bytes()), ..EMPTY },
        Missing::default(),
    );
}

#[test]
fn what_moved_before_stays_and_what_is_gone_of_it_is_counted() {
    let others = HashSet::from(["9-1".to_string()]);
    let backup: Files<&[u8]> = Files {
        ini: b"saved_text=a\tone\nshortcut=3,71\ttexts\tsaved:9-1\tb\nshortcut_off=x\ttext:a",
        bias: Some(b"pin\ttexts\tsaved:9-2\nbury\ttexts\ttext:gone\n"),
        history: Some(b"2\t\tsaved:id-0\n3\t\ttext:a\n1\tq\tsaved:9-1\n4\t\tsaved:9-2\n"),
    };
    let expected: Files<&[u8]> = Files {
        ini: b"shortcut=3,71\ttexts\tsaved:9-1\tb\nshortcut_off=x\tsaved:id-0",
        bias: backup.bias,
        history: Some(b"5\t\tsaved:id-0\n1\tq\tsaved:9-1\n4\t\tsaved:9-2\n"),
    };
    let missing = Missing { ini: 0, bias: 2, history: 1 };
    let output = super::migrate(&map(&["a"]), Some(&others), backup).unwrap();
    assert!(output.files.as_bytes() == expected && output.missing == missing);
    super::validate(&map(&["a"]), Some(&others), backup, expected, missing).unwrap();
}
