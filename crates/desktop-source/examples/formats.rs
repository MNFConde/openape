//! Human-operated, no-overwrite entry points for the shared project format helpers.
//!
//! Run with `cargo run -p openape-desktop-source --example formats -- <command> ...`.

use openape_cal_core::Role;
use openape_desktop_source::assist_formats;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

struct Args {
    command: String,
    input: PathBuf,
    output: PathBuf,
    measurements: Vec<String>,
    characteristics: Vec<String>,
    names: Vec<String>,
}

fn usage() -> &'static str {
    "格式入口用法：\n\
     cargo run -p openape-desktop-source --example formats -- project.a2l_export --input FILE --output NEW_FILE [--measurement SYMBOL]... [--characteristic SYMBOL]...\n\
     cargo run -p openape-desktop-source --example formats -- project.cdf_import --input FILE --output NEW_FILE [--name SYMBOL]...\n\
     cargo run -p openape-desktop-source --example formats -- project.dbc_import --input FILE --output NEW_FILE\n\
     输入与输出路径必须不同；输出必须不存在。A2L 导出要求显式列出 ELF 中每个变量的角色。"
}

fn parse_args() -> Result<Args, String> {
    let mut argv = env::args().skip(1);
    let command = argv.next().ok_or_else(|| usage().to_owned())?;
    if !matches!(
        command.as_str(),
        "project.a2l_export" | "project.cdf_import" | "project.dbc_import"
    ) {
        return Err(usage().to_owned());
    }
    let mut input = None;
    let mut output = None;
    let mut measurements = Vec::new();
    let mut characteristics = Vec::new();
    let mut names = Vec::new();
    while let Some(flag) = argv.next() {
        let value = argv
            .next()
            .ok_or_else(|| format!("缺少 {flag} 的参数\n{}", usage()))?;
        match flag.as_str() {
            "--input" if input.is_none() => input = Some(PathBuf::from(value)),
            "--output" if output.is_none() => output = Some(PathBuf::from(value)),
            "--measurement" => measurements.push(value),
            "--characteristic" => characteristics.push(value),
            "--name" => names.push(value),
            _ => return Err(format!("未知或重复参数：{flag}\n{}", usage())),
        }
    }
    let input = input.ok_or_else(|| format!("缺少 --input\n{}", usage()))?;
    let output = output.ok_or_else(|| format!("缺少 --output\n{}", usage()))?;
    if input == output {
        return Err("输入与输出路径不能相同".to_owned());
    }
    if command != "project.a2l_export" && (!measurements.is_empty() || !characteristics.is_empty())
    {
        return Err("--measurement/--characteristic 只适用于 project.a2l_export".to_owned());
    }
    if command != "project.cdf_import" && !names.is_empty() {
        return Err("--name 只适用于 project.cdf_import".to_owned());
    }
    Ok(Args {
        command,
        input,
        output,
        measurements,
        characteristics,
        names,
    })
}

fn read_bounded(path: &Path, limit: usize) -> Result<Vec<u8>, String> {
    let file =
        fs::File::open(path).map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    let mut bytes = Vec::new();
    file.take(limit.saturating_add(1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("读取 {} 失败：{error}", path.display()))?;
    if bytes.len() > limit {
        return Err(format!("输入超过 {limit} 字节上限"));
    }
    Ok(bytes)
}

fn run(args: Args) -> Result<(), String> {
    let result = match args.command.as_str() {
        "project.a2l_export" => {
            let bytes = read_bounded(&args.input, assist_formats::MAX_A2L_ELF_BYTES)?;
            let roles = args
                .measurements
                .into_iter()
                .map(|name| (name, Role::Measurement))
                .chain(
                    args.characteristics
                        .into_iter()
                        .map(|name| (name, Role::Characteristic)),
                )
                .collect::<Vec<_>>();
            let envelope = assist_formats::export_a2l_from_elf(&bytes, &roles, None)?;
            let value: serde_json::Value = serde_json::from_str(&envelope)
                .map_err(|error| format!("读取 A2L 导出结果失败：{error}"))?;
            value["data"]["text"]
                .as_str()
                .ok_or_else(|| "A2L 导出结果缺少文本".to_owned())?
                .as_bytes()
                .to_vec()
        }
        "project.cdf_import" | "project.dbc_import" => {
            let bytes = read_bounded(&args.input, assist_formats::MAX_INLINE_TEXT_BYTES)?;
            let text = std::str::from_utf8(&bytes)
                .map_err(|error| format!("输入不是有效 UTF-8：{error}"))?;
            let envelope = if args.command == "project.cdf_import" {
                assist_formats::import_cdf(text, &args.names)?
            } else {
                assist_formats::import_dbc(text)?
            };
            envelope.into_bytes()
        }
        _ => return Err(usage().to_owned()),
    };

    let mut output = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&args.output)
        .map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                format!("输出已存在，拒绝覆盖：{}", args.output.display())
            } else {
                format!("创建输出 {} 失败：{error}", args.output.display())
            }
        })?;
    output
        .write_all(&result)
        .map_err(|error| format!("写入输出 {} 失败：{error}", args.output.display()))?;
    output
        .flush()
        .map_err(|error| format!("完成输出 {} 失败：{error}", args.output.display()))?;
    println!("已写入 {}（{} 字节）", args.output.display(), result.len());
    Ok(())
}

fn main() -> ExitCode {
    match parse_args().and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn dbc_import_writes_shared_result_and_refuses_to_overwrite() {
        let dir = env::temp_dir().join(format!(
            "openape-formats-example-{}-{}",
            std::process::id(),
            NEXT_DIR.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).expect("创建隔离测试目录");
        let input = dir.join("input.dbc");
        let output = dir.join("result.json");
        fs::write(
            &input,
            "VERSION \"test\"\nBO_ 256 EngineData: 8 ECU\n SG_ Speed : 0|16@1+ (0.25,0) [0|10000] \"rpm\" ECU\n",
        )
        .expect("写入 DBC 输入");
        let args = Args {
            command: "project.dbc_import".to_owned(),
            input: input.clone(),
            output: output.clone(),
            measurements: Vec::new(),
            characteristics: Vec::new(),
            names: Vec::new(),
        };

        run(args).expect("DBC 人工入口运行");
        let contents = fs::read_to_string(&output).expect("读取导入结果");
        let json: serde_json::Value = serde_json::from_str(&contents).expect("结果为 JSON");
        assert_eq!(json["capability"], assist_formats::DBC_IMPORT_CAPABILITY);
        assert_eq!(json["data"]["messages"][0]["signals"][0]["name"], "Speed");

        let error = run(Args {
            command: "project.dbc_import".to_owned(),
            input,
            output: output.clone(),
            measurements: Vec::new(),
            characteristics: Vec::new(),
            names: Vec::new(),
        })
        .expect_err("既有输出不得覆盖");
        assert!(error.contains("拒绝覆盖"));
        assert_eq!(fs::read_to_string(&output).expect("原输出仍可读"), contents);
        fs::remove_dir_all(dir).expect("清理隔离测试目录");
    }
}
