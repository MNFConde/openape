//! 最近一次试验模板只用于重新填表。授权、审批、脚本审核与运行状态一律不保存。
use super::{Error, Template};
use crate::package::{create_unique, read_limited};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    path::Path,
};

const FILE: &str = "workflow-template.v1.json";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Draft {
    template: Template,
    parameters: [u64; 6],
    fingerprint: String,
}

impl Template {
    /// 只读取固定状态目录中的表单值。无缓存时返回空，不从归档恢复写入状态。
    pub fn recalled(dir: &Path) -> Result<Option<Self>, Error> {
        let path = dir.join(FILE);
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(Error::Storage),
            Ok(_) => {}
        }
        let bytes = read_limited(&path, 16384, "最近的标定流程模板").map_err(|_| Error::Storage)?;
        let mut draft: Draft = serde_json::from_slice(&bytes).map_err(|_| Error::Template)?;
        draft.template.restore_parameters(draft.parameters)?;
        if draft.template.fingerprint()? != draft.fingerprint {
            return Err(Error::Template);
        }
        Ok(Some(draft.template))
    }

    /// 只记忆操作者已接受的试验参数，原子替换同一状态目录的上次表单。
    pub fn remember(&self, dir: &Path) -> Result<(), Error> {
        let data = Draft {
            template: self.clone(),
            parameters: self.parameter_bits(),
            fingerprint: self.fingerprint()?,
        };
        let bytes = serde_json::to_vec(&data).map_err(|_| Error::Template)?;
        let path = dir.join(FILE);
        if let Ok(meta) = fs::symlink_metadata(&path)
            && !meta.is_file()
        {
            return Err(Error::Storage);
        }
        let (tmp, mut file) = create_unique(dir, ".workflow-template", |p| {
            OpenOptions::new().write(true).create_new(true).open(p)
        })
        .map_err(|_| Error::Storage)?;
        let saved = file.write_all(&bytes).and_then(|()| file.sync_all());
        drop(file);
        if saved.and_then(|()| fs::rename(&tmp, path)).is_err() {
            let _ = fs::remove_file(tmp);
            return Err(Error::Storage);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuse_round_trips_exact_fields_and_refuses_mismatched_or_unbounded_input() {
        let (dir, ()) = create_unique(&std::env::temp_dir(), "workflow-draft", |p| {
            fs::create_dir(p)
        })
        .unwrap();
        let path = dir.join(FILE);
        assert_eq!(Template::recalled(&dir).unwrap(), None);
        let mut t = Template::rpm("demo".into());
        t.target = f64::from_bits(0x4054_a9d9_42fc_45b5);
        t.remember(&dir).unwrap();
        assert_eq!(Template::recalled(&dir).unwrap(), Some(t.clone()));
        t.revision += 1;
        t.acceptance.high = 4000.25;
        t.remember(&dir).unwrap();
        assert_eq!(Template::recalled(&dir).unwrap(), Some(t));
        let mut draft: Draft = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        draft.template.samples += 1;
        fs::write(&path, serde_json::to_vec(&draft).unwrap()).unwrap();
        assert!(Template::recalled(&dir).is_err());
        fs::write(&path, vec![b' '; 16385]).unwrap();
        assert!(Template::recalled(&dir).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
}
