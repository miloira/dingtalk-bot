//! 各产品模块共用的小工具。原先在多个模块里各有一份相同的实现。
use serde_json::{Map, Value};

use crate::dingtalk::DtError;

/// 参数校验错误。
pub(crate) fn verr(msg: impl Into<String>) -> DtError {
    DtError::validation(msg)
}

/// UTF-16 码元数（服务端按 JS 字符串长度计算上限）。
pub(crate) fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Go `reflect.DeepEqual`（JSON 数字都按 float64 比较）。
pub(crate) fn json_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Number(x), Value::Number(y)) => match (x.as_f64(), y.as_f64()) {
            (Some(p), Some(q)) => p == q,
            _ => x == y,
        },
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| json_eq(p, q))
        }
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len() && x.iter().all(|(k, p)| y.get(k).is_some_and(|q| json_eq(p, q)))
        }
        _ => a == b,
    }
}

/// 流式计算文件 SHA-256（十六进制）。在阻塞线程池里执行，大文件不占 tokio 工作线程，也不整体读进内存。
pub(crate) async fn sha256_file(p: &std::path::Path) -> crate::dingtalk::DtResult<String> {
    use sha2::{Digest, Sha256};
    let p = p.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut f = std::fs::File::open(&p).map_err(|e| DtError::api(format!("读取文件失败: {e}")))?;
        let mut h = Sha256::new();
        std::io::copy(&mut f, &mut h).map_err(|e| DtError::api(format!("读取文件失败: {e}")))?;
        Ok(hex::encode(h.finalize()))
    })
    .await
    .map_err(|e| DtError::api(format!("计算 SHA-256 时出错: {e}")))?
}

/// 按顺序取第一个非空字符串字段（去首尾空白）；都没有返回空串。非字符串值忽略。
pub(crate) fn first_str(m: &Map<String, Value>, keys: &[&str]) -> String {
    keys.iter()
        .filter_map(|k| m.get(*k).and_then(Value::as_str))
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn helpers() {
        assert_eq!(utf16_len("a😀"), 3);
        assert!(json_eq(&json!({"a": [1, 2.0]}), &json!({"a": [1.0, 2]})));
        assert!(!json_eq(&json!({"a": 1}), &json!({"a": 1, "b": 2})));
        let m = json!({"a": "  ", "b": 3, "c": " x "});
        assert_eq!(first_str(m.as_object().unwrap(), &["a", "b", "c"]), "x");
        assert_eq!(first_str(m.as_object().unwrap(), &["z"]), "");
    }
}
