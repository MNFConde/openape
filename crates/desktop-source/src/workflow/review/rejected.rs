//! 已到达 execute，只接受结构化拒绝且无需恢复的终态。
//! 回执、任务历史、事务、审计和独立读回缺一不可。错误文案从不参与判定。
use super::*;
use openape_diag::FaultCode;
use openape_proto as p;

pub(super) fn diagnostic(r: &Value) -> Result<u32, Error> {
    let steps = r["steps"].as_array().ok_or(Error::Archive)?;
    let [.., dispatch, reject, end] = steps.as_slice() else {
        return Err(Error::Archive);
    };
    require(
        r["write"] == "rejected"
            && r["outcome"] == json!({"halted":"failed"})
            && dispatch["phase"] == "execute"
            && reject["phase"] == "rejected"
            && end["phase"] == "failed"
            && reject["diagnostic"] == end["diagnostic"],
    )?;
    let code = reject["diagnostic"].as_str().ok_or(Error::Archive)?;
    let fault = code
        .parse()
        .ok()
        .and_then(FaultCode::from_raw)
        .ok_or(Error::Archive)?;
    let canonical = fault.to_string();
    require(code == canonical.as_str())?;
    Ok(fault.get())
}

fn optional(dir: &Path, name: &str) -> Result<Vec<u8>, Error> {
    let path = dir.join(name);
    match fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Ok(m) if m.is_file() => {
            read_limited(&path, 64 << 20, "核查拒写").map_err(|_| Error::Storage)
        }
        _ => Err(Error::Storage),
    }
}

fn no_write(audit: &[u8], suffix: &str, report: &Value) -> Result<(), Error> {
    if audit.is_empty() {
        return Ok(());
    }
    for row in proof::rows(audit)? {
        let row = row?;
        let actor = row["actor"].as_str().ok_or(Error::Storage)?;
        require(report["owner_sha256"] != digest(actor))?;
        if let Some(id) = row.get("transaction") {
            require(!id.as_str().ok_or(Error::Storage)?.ends_with(suffix))?;
        }
    }
    Ok(())
}

fn receipt(data: &[u8], audit: &[u8], r: &Value, id: &str) -> Result<Value, Error> {
    let code = diagnostic(r)?;
    require(
        r["task"] == id
            && ["owner_sha256", "baseline_sha256", "template_sha256"]
                .iter()
                .all(|&key| {
                    r[key]
                        .as_str()
                        .is_some_and(super::super::template::valid_digest)
                }),
    )?;
    let suffix = format!("-ref-{id}");
    no_write(audit, &suffix, r)?;
    let records = if data.is_empty() {
        Vec::new()
    } else {
        proof::matching(data, &suffix)?
    };
    let batch = match records.as_slice() {
        // daemon 的批写预检和租约过期均可在建账前明确拒绝。禁止用空账推断其他诊断。
        [] if matches!(code, 4033 | 4021) => Value::Null,
        [intent, result] => {
            proof::refused_batch(intent, result, r, &suffix)?;
            json!({"id":intent["tx_id"],"sha256":digest(&json!([intent,result]).to_string())})
        }
        _ => return Err(Error::Quarantined),
    };
    Ok(
        json!({"reference":id,"operation":r["operation"],"diagnostic":code,
      "execution":"rejected","recovery":"not_required","batch":batch,
      "owner":r["owner_sha256"],"baseline":r["baseline_sha256"],"template":r["template_sha256"]}),
    )
}

pub(in super::super) fn capture(dir: &Path, r: &Value, id: &str) -> Result<Value, Error> {
    receipt(
        &optional(dir, "write-tx.jsonl")?,
        &optional(dir, "write-audit.jsonl")?,
        r,
        id,
    )
}

pub(super) fn verify(dir: &Path, r: &Value, id: &str) -> Result<String, Error> {
    let proof = capture(dir, r, id)?;
    require(r["rejection"] == proof)?;
    Ok(digest(&proof.to_string()))
}

async fn online(port: u16, r: &Value) -> Result<(), Error> {
    let mut client = p::write_client::WriteClient::new(proof::audit_channel(port).await?);
    let mut req = tonic::Request::new(p::Empty {});
    let tx = r["rejection"]["batch"]["id"].as_str();
    if let Some(id) = tx {
        req.metadata_mut().insert(
            p::TRANSACTION_HEADER,
            id.parse().map_err(|_| Error::Storage)?,
        );
    }
    let reply = client.list_audit(req).await.map_err(|_| Error::Baseline)?;
    let rows = &reply.get_ref().entries;
    proof::audit_scope(reply.metadata(), tx)?;
    match tx {
        Some(_) => require(rows.is_empty()),
        None => require(
            rows.iter()
                .all(|row| r["owner_sha256"] != digest(&row.actor)),
        ),
    }
}

async fn read(
    editor: &mut Editor,
    port: u16,
    r: &Value,
    t: &Template,
    binding: &ConfigTransactionBinding,
) -> Result<(f64, String), Error> {
    online(port, r).await?;
    editor
        .run(Action::Read(t.symbol.clone()))
        .await
        .map_err(|_| Error::Baseline)?;
    let (shape, values) = editor.draft(&t.symbol).ok_or(Error::Baseline)?;
    let [v] = values else {
        return Err(Error::Baseline);
    };
    require(
        editor.workflow_owner().is_some() && shape.is_empty() && v.is_finite() && *v != t.target,
    )?;
    let raw = editor
        .review_original(&t.symbol, binding)
        .ok_or(Error::Baseline)?;
    Ok((*v, crate::portable::sha256_hex(raw)))
}

pub(super) async fn inspect(
    dir: &Path,
    port: u16,
    r: &Value,
    t: &Template,
    id: &str,
    binding: &ConfigTransactionBinding,
) -> Result<(String, String, Option<String>), Error> {
    let hash = verify(dir, r, id)?;
    let mut editor = Editor::new(port);
    editor
        .acquire_workflow()
        .await
        .map_err(|_| Error::Baseline)?;
    let result = read(&mut editor, port, r, t, binding).await;
    editor
        .release_workflow()
        .await
        .map_err(|_| Error::Quarantined)?;
    let (value, raw_hash) = result?;
    let code = diagnostic(r)?;
    Ok((
        hash,
        format!(
            "运行 {id} · {} 明确拒写 · 诊断 {code} · 原值 {}，目标 {}，当前 {value} · 未重发",
            t.symbol, t.expected, t.target
        ),
        Some(raw_hash),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    const ID: &str = "00000000000000000000000000000001";
    fn report(code: &str) -> Value {
        json!({"task":ID,"operation":"1","write":"rejected","outcome":{"halted":"failed"},
          "owner_sha256":digest("human:desktop@1"),"baseline_sha256":digest("baseline"),
          "template_sha256":digest("template"),"template":{"symbol":"kp"},
          "steps":[{"phase":"execute"},{"phase":"rejected","diagnostic":code},{"phase":"failed","diagnostic":code}]})
    }
    #[test]
    fn preflight_needs_recognized_code_and_stored_attestation() {
        let dir = std::env::temp_dir().join(format!(
            "review-preflight-{:016x}",
            getrandom::u64().unwrap()
        ));
        fs::create_dir(&dir).unwrap();
        let mut r = report("4033");
        assert!(verify(&dir, &r, ID).is_err());
        r["rejection"] = capture(&dir, &r, ID).unwrap();
        assert!(verify(&dir, &r, ID).is_ok());
        r["rejection"]["recovery"] = json!("unknown");
        assert!(verify(&dir, &r, ID).is_err());
        assert!(capture(&dir, &report("4010"), ID).is_err());
        assert!(capture(&dir, &report("4021"), ID).is_ok());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn reject_unclosed_duplicate_committed_unrestored_and_conflicting_audit() {
        let tx = format!("write-21-10-7-ref-{ID}");
        let r = report("4010");
        let intent = json!({"kind":"intent","tx_id":tx,"schema_version":1,"actor":"human:desktop@1","started_at_ms":10,
          "items":[{"symbol":"kp","address":16,"len":4}],"mode":"with_a2l"});
        let result = json!({"kind":"result","tx_id":tx,"schema_version":1,"at_unix_ms":12,
          "committed":false,"failure":"not a decision input","unrestored":[]});
        let log = format!("{intent}\n{result}\n");
        let check = |j: &str, a: &str| receipt(j.as_bytes(), a.as_bytes(), &r, ID);
        assert_eq!(check(&log, "").unwrap()["batch"]["id"], tx);
        for bad in [
            format!("{intent}\n"),
            format!("{log}{log}"),
            format!("{result}\n{intent}\n"),
            log.trim_end().into(),
        ] {
            assert!(check(&bad, "").is_err());
        }
        for (key, value) in [
            ("committed", json!(true)),
            ("unrestored", json!(["kp"])),
            ("tx_id", json!("other")),
            ("at_unix_ms", json!(9)),
        ] {
            let mut changed = result.clone();
            changed[key] = value;
            assert!(check(&format!("{intent}\n{changed}\n"), "").is_err());
        }
        for row in [
            json!({"transaction":tx,"actor":"other"}),
            json!({"actor":"human:desktop@1"}),
        ] {
            assert!(check(&log, &format!("{row}\n")).is_err());
        }
    }
}
