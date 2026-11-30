//! 统一生成 OKX 私有 REST 认证使用的 UTC 毫秒时间戳。
//! 输入是当前时间，输出同时用于签名原文与认证头；不发送请求、不持有状态，也不处理 WS 秒时间戳。

use std::num::NonZeroU8;
use time::{
    OffsetDateTime, UtcOffset,
    format_description::well_known::{
        Iso8601,
        iso8601::{Config, TimePrecision},
    },
};

const REST_FORMAT: Iso8601<
    {
        Config::DEFAULT
            .set_time_precision(TimePrecision::Second {
                decimal_digits: NonZeroU8::new(3),
            })
            .encode()
    },
> = Iso8601;

pub(crate) fn rest_timestamp(now: OffsetDateTime) -> Result<String, time::error::Format> {
    now.to_offset(UtcOffset::UTC).format(&REST_FORMAT)
}

#[cfg(test)]
mod tests {
    use super::*;
    use time::format_description::well_known::Rfc3339;

    #[test]
    fn rest_timestamp_has_fixed_utc_millisecond_precision() {
        for (input, expected) in [
            (
                "2026-09-21T18:00:00.123456789+08:00",
                "2026-09-21T10:00:00.123Z",
            ),
            ("2026-09-21T10:00:00.120Z", "2026-09-21T10:00:00.120Z"),
            ("2026-09-21T10:00:00Z", "2026-09-21T10:00:00.000Z"),
        ] {
            let now = OffsetDateTime::parse(input, &Rfc3339).unwrap();
            assert_eq!(rest_timestamp(now).unwrap(), expected);
        }
    }
}
