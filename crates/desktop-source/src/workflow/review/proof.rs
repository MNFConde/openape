//! 一笔单标量事务须同时命中写账本、带事务标签的审计和 daemon 查询。
use super::*;
use crate::portable::sha256_hex;
use openape_proto as p;

#[derive(PartialEq, Eq)]
pub(super) struct Proof {
    pub tx: String,
    address: String,
    mode: String,
    pub after: String,
    pub before: String,
    pub digest: String,
}

pub(super) fn rows(bytes: &[u8]) -> Result<impl Iterator<Item = Result<Value, Error>> + '_, Error> {
    require(bytes.last() == Some(&b'\n'))?;
    Ok(bytes.split_inclusive(|c| *c == b'\n').map(|line| {
        require(line.len() <= 4 << 20)?;
        serde_json::from_slice(line).map_err(|_| Error::Storage)
    }))
}

fn exact_hex(value: &Value, len: usize) -> Result<String, Error> {
    let s = value.as_str().ok_or(Error::Storage)?;
    require(
        s.len() == len * 2
            && s.bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
    )?;
    Ok(s.into())
}

pub(super) fn matching(data: &[u8], suffix: &str) -> Result<Vec<Value>, Error> {
    let log = rows(data)?;
    let mut matched = Vec::new();
    for row in log {
        let row = row?;
        let id = row["tx_id"].as_str().ok_or(Error::Storage)?;
        require(
            row["schema_version"] == 1 && matches!(row["kind"].as_str(), Some("intent" | "result")),
        )?;
        if id.ends_with(suffix) {
            require(matched.len() < 2)?;
            matched.push(row);
        }
    }
    Ok(matched)
}
fn closed_batch(data: &[u8], suffix: &str) -> Result<(Value, Value), Error> {
    let matched = matching(data, suffix)?;
    let [intent, result]: [Value; 2] = matched.try_into().map_err(|_| Error::Quarantined)?;
    let tx = intent["tx_id"].as_str().ok_or(Error::Storage)?;
    require(
        intent["kind"] == "intent"
            && result["kind"] == "result"
            && result["tx_id"] == tx
            && result["committed"] == true
            && result["failure"] == ""
            && result["unrestored"] == json!([])
            && tx.starts_with("write-")
            && tx.len() <= 96,
    )?;
    Ok((intent, result))
}
struct Target<'a> {
    item: &'a Value,
    len: u64,
    address: u64,
    actor: &'a str,
    mode: &'a str,
}
fn target<'a>(intent: &'a Value, report: &Value) -> Result<Target<'a>, Error> {
    let [item] = intent["items"].as_array().ok_or(Error::Storage)?.as_slice() else {
        return Err(Error::Quarantined);
    };
    let len = item["len"].as_u64().ok_or(Error::Storage)?;
    require(matches!(len, 1 | 2 | 4 | 8) && item["symbol"] == report["template"]["symbol"])?;
    let address = item["address"].as_u64().ok_or(Error::Storage)?;
    require(address <= u64::from(u32::MAX))?;
    let actor = intent["actor"].as_str().ok_or(Error::Storage)?;
    require(actor.starts_with("human:desktop@") && report["owner_sha256"] == digest(actor))?;
    let mode = intent["mode"].as_str().ok_or(Error::Storage)?;
    require(matches!(mode, "elf_only" | "with_a2l"))?;
    Ok(Target {
        item,
        len,
        address,
        actor,
        mode,
    })
}
fn single_audit(audit: &[u8], tx: &str) -> Result<Value, Error> {
    let mut tagged = None;
    for row in rows(audit)? {
        let row = row?;
        require(row.is_object())?;
        if row["transaction"] == tx {
            require(tagged.is_none())?;
            tagged = Some(row);
        }
    }
    tagged.ok_or(Error::Quarantined)
}
fn batch_time(
    tx: &str,
    suffix: &str,
    intent: &Value,
    result: &Value,
) -> Result<std::ops::RangeInclusive<u64>, Error> {
    let start = intent["started_at_ms"].as_u64().ok_or(Error::Storage)?;
    let end = result["at_unix_ms"].as_u64().ok_or(Error::Storage)?;
    let canonical_start = start.to_string();
    let parts = tx
        .strip_suffix(suffix)
        .ok_or(Error::Storage)?
        .split('-')
        .collect::<Vec<_>>();
    require(
        parts.len() == 4
            && parts[1..]
                .iter()
                .all(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
            && parts[2] == canonical_start.as_str(),
    )?;
    require(start <= end)?;
    Ok(start..=end)
}
pub(super) fn verify(
    data: &[u8],
    audit: &[u8],
    report: &Value,
    task: &str,
) -> Result<Proof, Error> {
    let suffix = format!("-ref-{task}");
    let (intent, result) = closed_batch(data, &suffix)?;
    let tx = intent["tx_id"].as_str().ok_or(Error::Storage)?;
    let Target {
        item,
        len,
        address,
        actor,
        mode,
    } = target(&intent, report)?;
    let entry = single_audit(audit, tx)?;
    require(
        entry["actor"] == actor
            && entry["symbol"] == item["symbol"]
            && entry["address"] == format!("{address:#010x}")
            && entry["mode"] == mode,
    )?;
    require(
        batch_time(tx, &suffix, &intent, &result)?
            .contains(&entry["at_unix_ms"].as_u64().ok_or(Error::Storage)?),
    )?;
    let before = exact_hex(&entry["before"], len as usize)?;
    let after = exact_hex(&entry["after"], len as usize)?;
    let bytes = openape_cal_core::hex::decode(&before).ok_or(Error::Storage)?;
    require(before != after && report["baseline_sha256"] == sha256_hex(&bytes))?;
    Ok(Proof {
        address: format!("{address:#010x}"),
        mode: mode.into(),
        tx: tx.into(),
        before,
        after,
        digest: digest(&json!([intent, entry, result]).to_string()),
    })
}

pub(super) async fn audit_channel(port: u16) -> Result<tonic::transport::Channel, Error> {
    let channel = crate::history::endpoint(format!("http://127.0.0.1:{port}"))
        .map_err(|_| Error::Baseline)?
        .connect_timeout(Duration::from_secs(2))
        .timeout(Duration::from_secs(3))
        .connect()
        .await
        .map_err(|_| Error::Baseline)?;
    Ok(channel)
}
pub(super) fn audit_scope(
    headers: &tonic::metadata::MetadataMap,
    expected: Option<&str>,
) -> Result<(), Error> {
    let all = headers.get_all(p::TRANSACTION_HEADER);
    let mut values = all.iter();
    let actual = values
        .next()
        .map(|value| value.to_str().map_err(|_| Error::Storage))
        .transpose()?;
    require(values.next().is_none() && actual == expected)
}

pub(super) async fn live(port: u16, report: &Value, proof: &Proof) -> Result<(), Error> {
    let channel = audit_channel(port).await?;
    let mut request = tonic::Request::new(p::Empty {});
    request.metadata_mut().insert(
        p::TRANSACTION_HEADER,
        proof.tx.parse().map_err(|_| Error::Storage)?,
    );
    let reply = p::write_client::WriteClient::new(channel)
        .list_audit(request)
        .await
        .map_err(|_| Error::Baseline)?;
    audit_scope(reply.metadata(), Some(&proof.tx))?;
    let [row] = reply.get_ref().entries.as_slice() else {
        return Err(Error::Quarantined);
    };
    require(
        row.address == proof.address
            && row.mode == proof.mode
            && report["owner_sha256"] == digest(&row.actor)
            && report["template"]["symbol"] == row.symbol
            && row
                .before_hex
                .replace(' ', "")
                .eq_ignore_ascii_case(&proof.before)
            && row
                .after_hex
                .replace(' ', "")
                .eq_ignore_ascii_case(&proof.after),
    )
}

pub(super) fn refused_batch(
    intent: &Value,
    result: &Value,
    report: &Value,
    suffix: &str,
) -> Result<(), Error> {
    let tx = intent["tx_id"].as_str().ok_or(Error::Storage)?;
    require(
        intent["kind"] == "intent"
            && result["kind"] == "result"
            && result["tx_id"] == tx
            && result["committed"].as_bool() == Some(false)
            && result["unrestored"] == json!([])
            && result["failure"].as_str().is_some_and(|s| !s.is_empty())
            && tx.starts_with("write-")
            && tx.len() <= 96,
    )?;
    let _target = target(intent, report)?;
    let _window = batch_time(tx, suffix, intent, result)?;
    Ok(())
}
