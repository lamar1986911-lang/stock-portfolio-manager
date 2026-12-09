//! OTC mutual fund (场外基金) support via East Money's LSJZ NAV endpoint.
//!
//! OTC funds are not exchange-listed, so they have no `sh`/`sz` secid and the
//! regular stock quote/kline endpoints cannot serve them. This module maps a
//! bare six-digit fund code to its confirmed NAV history so both realtime
//! holdings and performance snapshots can work.

use crate::models::StockQuote;
use crate::services::http_client;
use chrono::{NaiveDate, Utc};
use serde::Deserialize;
use std::time::Duration;

const PAGE_SIZE: usize = 20;
const MAX_PAGES: usize = 100;
const REQUEST_TIMEOUT_RETRIES: usize = 3;

/// Exchange prefixes used by the frontend when canonicalising mainland codes.
/// A bare six-digit code that matches one of these is an exchange-listed
/// stock/ETF, not an OTC fund.
const SH_PREFIXES: [&str; 7] = ["600", "601", "603", "605", "688", "900", "5"];
const SZ_PREFIXES: [&str; 10] = [
    "000", "001", "002", "003", "004", "300", "301", "200", "15", "16",
];

/// Returns true for a bare six-digit OTC fund code such as `110051` or
/// `020084`. Codes that look like exchange-listed instruments are excluded.
pub(super) fn is_bare_otc_fund_code(symbol: &str) -> bool {
    let symbol = symbol.trim();
    if symbol.len() != 6 || !symbol.chars().all(|ch| ch.is_ascii_digit()) {
        return false;
    }
    !SH_PREFIXES
        .iter()
        .chain(SZ_PREFIXES.iter())
        .any(|prefix| symbol.starts_with(*prefix))
}

#[derive(Debug, Deserialize)]
struct LsjzResponse {
    #[serde(rename = "Data")]
    data: Option<LsjzData>,
    #[serde(rename = "ErrCode")]
    err_code: Option<i64>,
    #[serde(rename = "ErrMsg")]
    err_msg: Option<String>,
    #[serde(rename = "TotalCount")]
    total_count: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct LsjzData {
    #[serde(rename = "LSJZList")]
    list: Vec<LsjzRow>,
}

#[derive(Debug, Deserialize)]
struct LsjzRow {
    #[serde(rename = "FSRQ")]
    date: String,
    #[serde(rename = "DWJZ")]
    nav: String,
    #[serde(rename = "JZZZL")]
    change_percent: Option<String>,
}

impl LsjzRow {
    fn nav_value(&self) -> Option<f64> {
        self.nav.trim().parse::<f64>().ok().filter(|v| *v > 0.0)
    }

    fn percent_value(&self) -> Option<f64> {
        self.change_percent
            .as_deref()
            .and_then(|value| value.trim().parse::<f64>().ok())
    }
}

fn lsjz_url(
    code: &str,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    page_index: usize,
) -> String {
    let mut url = format!(
        "https://api.fund.eastmoney.com/f10/lsjz?fundCode={}&pageIndex={}&pageSize={}",
        code, page_index, PAGE_SIZE
    );
    if let Some(start) = start {
        url.push_str(&format!("&startDate={}", start.format("%Y-%m-%d")));
    }
    if let Some(end) = end {
        url.push_str(&format!("&endDate={}", end.format("%Y-%m-%d")));
    }
    // Cache-busting timestamp used by the fund site itself.
    url.push_str(&format!(
        "&_={}",
        Utc::now().timestamp_millis()
    ));
    url
}

async fn fetch_lsjz_page(
    code: &str,
    start: Option<NaiveDate>,
    end: Option<NaiveDate>,
    page_index: usize,
) -> Result<LsjzResponse, String> {
    let url = lsjz_url(code, start, end, page_index);
    let mut last_error = String::new();
    for attempt in 0..=REQUEST_TIMEOUT_RETRIES {
        let result = http_client::eastmoney_client().get(&url).send().await;
        match result {
            Ok(response) if response.status().is_success() => {
                let body = response
                    .text()
                    .await
                    .map_err(|error| format!("failed to read fund NAV response for {}: {}", code, error))?;
                let payload: LsjzResponse = serde_json::from_str(&body).map_err(|error| {
                    format!(
                        "failed to parse fund NAV response for {}: {} (body: {})",
                        code,
                        error,
                        body.chars().take(200).collect::<String>()
                    )
                })?;
                if let Some(err_code) = payload.err_code {
                    if err_code != 0 {
                        return Err(format!(
                            "fund NAV API error for {}: code={} message={}",
                            code,
                            err_code,
                            payload.err_msg.unwrap_or_default()
                        ));
                    }
                }
                return Ok(payload);
            }
            Ok(response) => {
                last_error = format!("fund NAV API HTTP {} for {}", response.status(), code);
            }
            Err(error) => {
                last_error = format!("fund NAV request failed for {}: {}", code, error);
            }
        }
        if attempt < REQUEST_TIMEOUT_RETRIES {
            tokio::time::sleep(Duration::from_millis(500 * 2u64.pow(attempt as u32))).await;
        }
    }
    Err(last_error)
}

fn rows_from(payload: LsjzResponse) -> Vec<LsjzRow> {
    payload.data.map(|data| data.list).unwrap_or_default()
}

/// Fetch the latest confirmed NAV as a regular [`StockQuote`] so OTC funds can
/// share the same holdings pipeline as exchange-listed instruments.
pub(super) async fn fetch_fund_nav_quote(symbol: &str) -> Result<StockQuote, String> {
    let code = symbol.trim();
    let payload = fetch_lsjz_page(code, None, None, 1).await?;
    let rows = rows_from(payload);
    let latest = rows
        .first()
        .ok_or_else(|| format!("no NAV data returned for fund {}", code))?;
    let latest_nav = latest
        .nav_value()
        .ok_or_else(|| format!("invalid latest NAV for fund {}", code))?;
    let previous_nav = rows
        .get(1)
        .and_then(LsjzRow::nav_value)
        .unwrap_or(latest_nav);
    let change = latest_nav - previous_nav;
    let change_percent = latest
        .percent_value()
        .unwrap_or_else(|| {
            if previous_nav > 0.0 {
                change / previous_nav * 100.0
            } else {
                0.0
            }
        });

    Ok(StockQuote {
        symbol: code.to_string(),
        name: code.to_string(),
        market: "CN".to_string(),
        current_price: latest_nav,
        previous_close: previous_nav,
        change,
        change_percent,
        high: latest_nav,
        low: latest_nav,
        volume: 0,
        updated_at: Utc::now().to_rfc3339(),
        ..Default::default()
    })
}

/// Fetch confirmed NAV history for an OTC fund, paginated (the LSJZ endpoint
/// caps pages at 20 rows). Results are sorted ascending and de-duplicated.
pub(super) async fn fetch_fund_nav_history(
    symbol: &str,
    start_date: NaiveDate,
    end_date: NaiveDate,
) -> Result<Vec<(NaiveDate, f64)>, String> {
    let code = symbol.trim();
    let mut result: Vec<(NaiveDate, f64)> = Vec::new();
    let mut page_index = 1usize;
    let mut collected = 0usize;

    loop {
        let payload = fetch_lsjz_page(code, Some(start_date), Some(end_date), page_index).await?;
        let total_count = payload.total_count.unwrap_or(0).max(0) as usize;
        let rows = rows_from(payload);
        if rows.is_empty() {
            break;
        }

        collected += rows.len();
        for row in &rows {
            let Ok(date) = NaiveDate::parse_from_str(row.date.trim(), "%Y-%m-%d") else {
                continue;
            };
            if date < start_date || date > end_date {
                continue;
            }
            if let Some(nav) = row.nav_value() {
                result.push((date, nav));
            }
        }

        let reached_total = total_count > 0 && collected >= total_count;
        if rows.len() < PAGE_SIZE || reached_total || page_index >= MAX_PAGES {
            break;
        }
        page_index += 1;
    }

    result.sort_by_key(|(date, _)| *date);
    result.dedup_by_key(|(date, _)| *date);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::is_bare_otc_fund_code;

    #[test]
    fn recognises_otc_fund_codes_and_rejects_exchange_codes() {
        assert!(is_bare_otc_fund_code("110051"));
        assert!(is_bare_otc_fund_code("020084"));
        assert!(is_bare_otc_fund_code("021000"));
        assert!(is_bare_otc_fund_code("021778"));

        assert!(!is_bare_otc_fund_code("sh600519"));
        assert!(!is_bare_otc_fund_code("sz000858"));
        assert!(!is_bare_otc_fund_code("600519"));
        assert!(!is_bare_otc_fund_code("000858"));
        assert!(!is_bare_otc_fund_code("513500"));
        assert!(!is_bare_otc_fund_code("159509"));
        assert!(!is_bare_otc_fund_code("AAPL"));
    }
}
