//! 在 JSON Value 合并同名键之前，按原始请求核对标定审批参数。
use openape_proto::{point_request, version_request, workflow_request};
use serde::{Deserialize, de::IgnoredAny};
use serde_json::Value;

#[derive(Deserialize)]
struct Call<T> {
    #[serde(rename = "method")]
    _method: IgnoredAny,
    #[serde(rename = "params")]
    _params: Params<T>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Params<T> {
    #[serde(rename = "name")]
    _name: IgnoredAny,
    #[serde(rename = "arguments")]
    _arguments: Arguments<T>,
    _meta: Option<IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments<T> {
    #[serde(rename = "request")]
    _request: T,
}

// 即使最后出现的工具名属于旧路由，也不能接受被 JSON Value 覆盖的路由字段。
#[derive(Deserialize)]
struct Routing {
    #[serde(rename = "method")]
    _method: IgnoredAny,
    #[serde(rename = "params")]
    _params: RoutingParams,
}

#[derive(Deserialize)]
struct RoutingParams {
    #[serde(rename = "name")]
    _name: IgnoredAny,
    #[serde(rename = "arguments")]
    _arguments: Option<IgnoredAny>,
}

pub(crate) fn malformed(line: &str, rpc: &Value) -> bool {
    if rpc["method"] != "tools/call" {
        return false;
    }
    let params = &rpc["params"];
    let parsed = match params["name"].as_str() {
        Some("calibration_operating_point") => {
            serde_json::from_str::<Call<point_request::Request>>(line).is_ok()
        }
        Some("calibration_versions") => {
            serde_json::from_str::<Call<version_request::Request>>(line).is_ok()
        }
        Some("calibration_workflow") => {
            serde_json::from_str::<Call<workflow_request::Request>>(line).is_ok()
        }
        Some(_) => return serde_json::from_str::<Routing>(line).is_err(),
        None => return false,
    };
    !parsed || !params["arguments"]["request"].is_object()
}
