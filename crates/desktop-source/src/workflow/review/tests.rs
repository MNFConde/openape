use super::*;
const ID: &str = "123456789abcdef00000000000000001";

#[test]
fn require_closed_unique_correlated_write() {
    let tx = format!("write-21-10-7-ref-{ID}");
    let actor = "human:desktop@sample";
    let report = json!({"owner_sha256":digest(actor),"template":{"symbol":"kp"},"baseline_sha256":crate::portable::sha256_hex(&[1])});
    let intent = json!({"tx_id":tx,"kind":"intent","schema_version":1,"actor":actor,"mode":"with_a2l","started_at_ms":10,"items":[{"symbol":"kp","address":16,"len":1}]});
    let result = json!({"tx_id":tx,"kind":"result","schema_version":1,"at_unix_ms":12,"committed":true,"failure":"","unrestored":[]});
    let entry = json!({"transaction":tx,"actor":actor,"mode":"with_a2l","address":"0x00000010","at_unix_ms":11,"symbol":"kp","before":"01","after":"02"});
    let journal = format!("{intent}\n{result}\n");
    let audit = format!("{entry}\n");
    let verify = |j: &str, a: &str| proof::verify(j.as_bytes(), a.as_bytes(), &report, ID);
    assert!(verify(&journal, &audit).is_ok());
    for j in [
        format!("{intent}\n"),
        format!("{journal}{journal}"),
        journal.trim_end().into(),
        format!("{result}\n{intent}\n"),
    ] {
        assert!(verify(&j, &audit).is_err());
    }
    assert!(verify(&journal, &format!("{audit}{audit}")).is_err());
    for (k, v) in [
        ("committed", json!(false)),
        ("failure", json!("timeout")),
        ("unrestored", json!(["kp"])),
        ("tx_id", json!("another")),
    ] {
        let mut bad = result.clone();
        bad[k] = v;
        assert!(
            verify(&format!("{intent}\n{bad}\n"), &audit).is_err(),
            "{k}"
        );
    }
    for (k, v) in [
        ("transaction", json!("foreign")),
        ("mode", json!("elf_only")),
        ("address", json!("0x00000011")),
        ("symbol", json!("other")),
        ("actor", json!("human:desktop@other")),
        ("before", json!("00")),
        ("after", json!("0")),
        ("at_unix_ms", json!(13)),
    ] {
        let mut bad = entry.clone();
        bad[k] = v;
        assert!(verify(&journal, &format!("{bad}\n")).is_err(), "{k}");
    }
}

#[test]
fn unknown_needs_exact_authorized_history_and_original_marker() {
    let marker = Pending {
        task: ID.into(),
        operation: 1,
        fingerprint: digest("approved"),
    };
    let steps = [
        "received",
        "triggered",
        "measured",
        "intent_shown",
        "authorized",
        "execute",
        "unknown",
    ]
    .map(|phase| json!({"phase":phase}));
    let r = json!({"task":ID,"operation":"1","template_sha256":marker.fingerprint,"write":"unknown","outcome":{"halted":"unknown"},"steps":steps});
    assert!(matches!(
        phases(&r, Some(&marker)),
        Ok(Disposition::Committed)
    ));
    assert!(phases(&r, None).is_err());
    for i in 0..steps.len() {
        let mut bad = r.clone();
        bad["steps"].as_array_mut().unwrap().remove(i);
        assert!(phases(&bad, Some(&marker)).is_err());
    }
    let mut bad = r.clone();
    bad["template_sha256"] = json!(digest("new"));
    assert!(phases(&bad, Some(&marker)).is_err());
    bad["write"] = json!("not_sent");
    bad["outcome"]["halted"] = json!("denied");
    bad["steps"][6]["phase"] = json!("denied");
    assert!(phases(&bad, None).is_err());
    bad["steps"].as_array_mut().unwrap().remove(5);
    assert!(matches!(phases(&bad, None), Ok(Disposition::Unsent)));
    assert!(phases(&bad, Some(&marker)).is_err());
}

#[test]
fn reset_rejects_stale_pending_io_failure_and_corruption() {
    let dir =
        std::env::temp_dir().join(format!("workflow-reset-{:016x}", getrandom::u64().unwrap()));
    fs::create_dir(&dir).unwrap();
    Emergency::trip(&dir, None).unwrap();
    let stale = Emergency::preview(&dir).unwrap();
    Emergency::trip(&dir, None).unwrap();
    assert!(stale.confirm().is_err());
    let stale = Emergency::preview(&dir).unwrap();
    fs::write(dir.join("workflow.pending"), b"broken").unwrap();
    assert!(stale.confirm().is_err() && Emergency::preview(&dir).is_err());
    fs::remove_file(dir.join("workflow.pending")).unwrap();
    let log = dir.join("workflow.review.jsonl");
    fs::create_dir(&log).unwrap();
    assert!(Emergency::preview(&dir).unwrap().confirm().is_err());
    assert!(latched(&dir));
    fs::remove_dir(&log).unwrap();
    Emergency::preview(&dir).unwrap().confirm().unwrap();
    assert!(!latched(&dir));
    fs::write(
        dir.join("workflow.emergency"),
        json!({"nonce":ID}).to_string(),
    )
    .unwrap();
    assert!(Emergency::preview(&dir).is_err());
    fs::write(dir.join("workflow.emergency"), b"{").unwrap();
    assert!(latched(&dir) && Emergency::preview(&dir).is_err());
    assert!(Emergency::trip(&dir, None).is_err());
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn operation_requires_canonical_decimal_string() {
    for id in [0, 1, u64::MAX] {
        assert!(canonical_operation(
            &json!({"operation":id.to_string()}),
            id
        ));
        for value in [
            json!(id),
            json!(format!("0{id}")),
            json!(format!("+{id}")),
            Value::Null,
        ] {
            assert!(!canonical_operation(&json!({"operation":value}), id));
        }
    }
}

#[test]
fn reject_marker_and_text_cannot_replace_structured_receipt() {
    let marker = Pending {
        task: ID.into(),
        operation: 1,
        fingerprint: digest("approved"),
    };
    let mut steps = [
        "received",
        "triggered",
        "measured",
        "intent_shown",
        "authorized",
        "execute",
        "rejected",
        "failed",
    ]
    .map(|phase| json!({"phase":phase}));
    for step in &mut steps[6..] {
        step["diagnostic"] = json!("4033");
    }
    let mut report = json!({"task":ID,"operation":"1","write":"rejected","outcome":{"halted":"failed"},"steps":steps});
    assert!(matches!(phases(&report, None), Ok(Disposition::Rejected)));
    assert!(phases(&report, Some(&marker)).is_err());
    report["outcome"]["halted"] = json!("unknown");
    assert!(phases(&report, None).is_err());
    report["outcome"]["halted"] = json!("failed");
    report["steps"][6]["diagnostic"] = json!("明确拒写");
    assert!(phases(&report, None).is_err());
    report["steps"].as_array_mut().unwrap().remove(6);
    assert!(phases(&report, None).is_err());
}

#[test]
fn audit_scope_requires_exactly_the_requested_transaction() {
    let key = openape_proto::TRANSACTION_HEADER;
    let mut headers = tonic::metadata::MetadataMap::new();
    assert!(proof::audit_scope(&headers, None).is_ok());
    assert!(proof::audit_scope(&headers, Some("write-a")).is_err());
    headers.insert(key, "write-a".parse().unwrap());
    assert!(proof::audit_scope(&headers, None).is_err());
    assert!(proof::audit_scope(&headers, Some("write-a")).is_ok());
    assert!(proof::audit_scope(&headers, Some("write-b")).is_err());
    for other in ["write-a", "write-b"] {
        let mut repeated = headers.clone();
        repeated.append(key, other.parse().unwrap());
        assert!(proof::audit_scope(&repeated, Some("write-a")).is_err());
    }
}
