//! 工程内 UI 配置不进入采集 RPC，依赖文件只在显式打开工程时交给独立侧车。
use crate::portable::{CONFIG_FILE, DEPENDENCY_FIELDS, PortableProject};
use openape_workbench::Workbench;
use serde::{Deserialize, Serialize};
use std::{num::NonZeroUsize, path::Path};

/// 仅保存有序身份和页名，不保存采集历史。
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layout {
    active: usize,
    pages: Vec<(String, Vec<String>)>,
}
impl Layout {
    /// 对当前工作台取轻量快照。
    pub fn capture(data: &Workbench) -> Self {
        Self {
            active: data.active_page(),
            pages: data
                .page_members()
                .map(|(n, s)| (n.to_owned(), s.to_vec()))
                .collect(),
        }
    }
    /// 从工程恢复分页，旧工程默认单页。
    pub fn parse(config: &str) -> Result<Self, String> {
        let mut table = toml::from_str::<toml::Table>(config).map_err(|e| e.to_string())?;
        let mut model = Workbench::new(NonZeroUsize::MIN);
        if let Some(value) = table.remove("workbench") {
            let layout: Self = value
                .try_into()
                .map_err(|e: toml::de::Error| e.to_string())?;
            model.restore_pages(layout.pages, layout.active)?;
        }
        Ok(Self::capture(&model))
    }
    /// 将布局原子应用到现有模型。
    pub fn restore(self, data: &mut Workbench) -> Result<(), String> {
        data.restore_pages(self.pages, self.active)
    }
    /// 合并 UI 部分并内嵌依赖。
    pub fn pack(&self, config: &str, base: &Path) -> Result<PortableProject, String> {
        let mut table = toml::from_str::<toml::Table>(config).map_err(|e| e.to_string())?;
        table.insert(
            "workbench".into(),
            toml::Value::try_from(self).map_err(|e| e.to_string())?,
        );
        PortableProject::pack_config(&toml::to_string(&table).map_err(|e| e.to_string())?, base)
    }
}

/// 校验布局后才发布包内文件。目标必须为空。
pub fn extract(package: &Path, destination: &Path) -> Result<(), String> {
    let contents = PortableProject::read(package)?;
    Layout::parse(&contents.config)?;
    contents.materialize_redirected(destination)?;
    Ok(())
}

/// 已提取的工程，显式打开时构造侧车参数。
#[derive(Clone)]
pub struct Project {
    /// 原始配置供编辑和再次导出。
    pub config: String,
    /// 工况与选量。
    pub layout: Layout,
    /// 只传递本地配置和已提取的依赖文件。
    pub args: Vec<String>,
}
impl Project {
    /// 只接受工程目录内的文件，拒绝导入完成后被篡改的越界引用。
    pub fn open(dir: &Path) -> Result<Self, String> {
        let dir = dir.canonicalize().map_err(|e| e.to_string())?;
        let path = dir.join(CONFIG_FILE);
        let config = super::portable::read_config_file(&path)?;
        let table = toml::from_str::<toml::Table>(&config).map_err(|e| e.to_string())?;
        let mut args = vec!["--config".into(), path.to_string_lossy().into_owned()];
        for (key, _) in DEPENDENCY_FIELDS {
            if let Some(value) = table.get(key) {
                let file = dir
                    .join(value.as_str().ok_or_else(|| format!("{key} 路径无效"))?)
                    .canonicalize()
                    .map_err(|e| format!("{key}：{e}"))?;
                if !file.starts_with(&dir) || !file.is_file() {
                    return Err(format!("{key} 不在工程目录中"));
                }
                args.extend([format!("--{key}"), file.to_string_lossy().into_owned()]);
            }
        }
        let layout = Layout::parse(&config)?;
        Ok(Self {
            config,
            layout,
            args,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shared_references_round_trip_before_first_sample() {
        let mut data = Workbench::new(NonZeroUsize::MIN);
        data.restore_pages(
            vec![
                ("低速".into(), vec!["a".into()]),
                ("高速".into(), vec!["b".into(), "a".into()]),
            ],
            1,
        )
        .unwrap();
        let pack = Layout::capture(&data)
            .pack("schema_version=1", Path::new("."))
            .unwrap();
        let bytes = pack.encode().unwrap();
        let mut restored = Workbench::new(NonZeroUsize::MIN);
        Layout::parse(&PortableProject::decode(&bytes).unwrap().config)
            .unwrap()
            .restore(&mut restored)
            .unwrap();
        restored.reset_stream();
        assert_eq!(restored.selected(), ["b", "a"]);
        assert!(restored.show_page(0));
        assert_eq!(restored.selected(), ["a"]);
        assert!(
            restored
                .restore_pages(vec![("x".into(), vec!["a".into(), "a".into()])], 0)
                .is_err()
        );
        assert_eq!(restored.selected(), ["a"]);
    }
}
