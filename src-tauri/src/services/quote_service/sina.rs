//! Fallback US daily history via Sina Finance.
//!
//! Sina returns a JSONP document containing the full daily OHLC history of a
//! US ticker. It is reachable in networks where Yahoo/EastMoney history is
//! blocked, so it is used as a last-resort fallback before Yahoo.

use crate::services::http_client;
use chrono::NaiveDate;
use serde::Deserialize;

#[derive(Debug, Deserialize)]
struct SinaDailyRow {
    d: String,
    c: String,
}

#[derive(Debug, Deserialize)]
struct SinaCnRow {
    day: String,
    close: String,
}

/// Fetch daily closes for a mainland stock/ETF from Sina Finance.
pub(super) async fn fetch_cn_history_sina(
    symbol: &str,
    start_date: NaiveDate,
    end_date: NaiveDate,
) -> Result<Vec<(NaiveDate, f64)>, String> {
    let symbol = symbol.trim().to_lowercase();
    let url = format!(
        "https://money.finance.sina.com.cn/quotes_service/api/json_v2.php/CN_MarketData.getKLineData?symbol={symbol}&scale=240&ma=no&datalen=1023"
    );

    let response = http_client::eastmoney_client()
        .get(url.as_str())
        .send()
        .await
        .map_err(|error| format!("Sina CN history request failed for {}: {}", symbol, error))?;

    if !response.status().is_success() {
        return Err(format!(
            "Sina CN history HTTP {} for {}",
            response.status(),
            symbol
        ));
    }

    let body = response
        .text()
        .await
        .map_err(|error| format!("Sina CN history read error for {}: {}", symbol, error))?;

    let rows: Vec<SinaCnRow> = serde_json::from_str(body.trim())
        .map_err(|error| format!("Sina CN history parse error for {}: {}", symbol, error))?;

    let mut result: Vec<(NaiveDate, f64)> = rows
        .into_iter()
        .filter_map(|row| {
            let date = NaiveDate::parse_from_str(row.day.trim(), "%Y-%m-%d").ok()?;
            let close = row.close.trim().parse::<f64>().ok().filter(|value| *value > 0.0)?;
            (date >= start_date && date <= end_date).then_some((date, close))
        })
        .collect();

    result.sort_by_key(|(date, _)| *date);
    result.dedup_by_key(|(date, _)| *date);
    Ok(result)
}

/// Fetch daily closes for a US ticker from Sina Finance.
pub(super) async fn fetch_us_history_sina(
    symbol: &str,
    start_date: NaiveDate,
    end_date: NaiveDate,
) -> Result<Vec<(NaiveDate, f64)>, String> {
    let symbol = symbol.trim().to_uppercase();
    let url = format!(
        "https://stock.finance.sina.com.cn/usstock/api/jsonp.php/var%20_{symbol}=/US_MinKService.getDailyK?symbol={symbol}&___qn=3"
    );

    let response = http_client::eastmoney_client()
        .get(url.as_str())
        .send()
        .await
        .map_err(|error| format!("Sina US history request failed for {}: {}", symbol, error))?;

    if !response.status().is_success() {
        return Err(format!(
            "Sina US history HTTP {} for {}",
            response.status(),
            symbol
        ));
    }

    let body = response
        .text()
        .await
        .map_err(|error| format!("Sina US history read error for {}: {}", symbol, error))?;

    let start = body
        .find('[')
        .ok_or_else(|| format!("Sina US history: no array for {}", symbol))?;
    let end = body
        .rfind(']')
        .ok_or_else(|| format!("Sina US history: no array end for {}", symbol))?;
    if end <= start {
        return Err(format!("Sina US history: malformed array for {}", symbol));
    }

    let rows: Vec<SinaDailyRow> = serde_json::from_str(&body[start..=end])
        .map_err(|error| format!("Sina US history parse error for {}: {}", symbol, error))?;

    let mut result: Vec<(NaiveDate, f64)> = rows
        .into_iter()
        .filter_map(|row| {
            let date = NaiveDate::parse_from_str(row.d.trim(), "%Y-%m-%d").ok()?;
            let close = row.c.trim().parse::<f64>().ok().filter(|value| *value > 0.0)?;
            (date >= start_date && date <= end_date).then_some((date, close))
        })
        .collect();

    result.sort_by_key(|(date, _)| *date);
    result.dedup_by_key(|(date, _)| *date);
    Ok(result)
}
