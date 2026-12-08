//! 运行期设置：环境变量契约与解析。
//!
//! 服务端与模板下载共用一个上游超时，避免订阅和底模各自超时、排障时对不上。

use std::time::Duration;

/// 上游 HTTP 抓取（订阅、远程底模）的默认超时。
pub const DEFAULT_UPSTREAM_TIMEOUT_SECS: u64 = 30;

/// 解析 `UPSTREAM_TIMEOUT_SECS`：未设置或空值用默认值，非法值或 0 直接报错。
///
/// 不静默回退：写错单位或填成 0 时，悄悄用默认值会让「调了超时却没生效」难以察觉。
pub fn parse_upstream_timeout(raw: Option<&str>) -> Result<Duration, String> {
    let Some(raw) = raw.map(str::trim).filter(|v| !v.is_empty()) else {
        return Ok(Duration::from_secs(DEFAULT_UPSTREAM_TIMEOUT_SECS));
    };
    let secs: u64 = raw
        .parse()
        .map_err(|_| format!("UPSTREAM_TIMEOUT_SECS 非法: {raw}（需要正整数秒）"))?;
    if secs == 0 {
        return Err("UPSTREAM_TIMEOUT_SECS 必须大于 0".into());
    }
    Ok(Duration::from_secs(secs))
}

/// 读取进程环境中的上游超时。
pub fn upstream_timeout() -> Result<Duration, String> {
    parse_upstream_timeout(std::env::var("UPSTREAM_TIMEOUT_SECS").ok().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_or_blank_uses_default() {
        assert_eq!(
            parse_upstream_timeout(None).unwrap(),
            Duration::from_secs(30)
        );
        assert_eq!(
            parse_upstream_timeout(Some("")).unwrap(),
            Duration::from_secs(30)
        );
        assert_eq!(
            parse_upstream_timeout(Some("   ")).unwrap(),
            Duration::from_secs(30)
        );
    }

    #[test]
    fn explicit_seconds_are_used() {
        assert_eq!(
            parse_upstream_timeout(Some("5")).unwrap(),
            Duration::from_secs(5)
        );
        assert_eq!(
            parse_upstream_timeout(Some(" 120 ")).unwrap(),
            Duration::from_secs(120)
        );
    }

    /// 非法值与 0 必须报错：静默回退默认值会掩盖配置错误。
    #[test]
    fn invalid_values_are_rejected() {
        for raw in ["0", "abc", "30s", "-1"] {
            assert!(parse_upstream_timeout(Some(raw)).is_err(), "{raw} 应被拒");
        }
    }
}
