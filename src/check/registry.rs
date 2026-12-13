//! Compact, typed boundary for cheburcheck.ru. Only the normalized host is sent.
use crate::Context;
use anyhow::{Result, ensure};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};
use std::sync::Mutex;
use std::time::{Duration, Instant};

const API: &str = "https://cheburcheck.ru/api/v1";
const STATUS_TTL: Duration = Duration::from_secs(300);
static STATUS: Mutex<Option<(Instant, Value)>> = Mutex::new(None);

pub(super) fn client() -> Result<Client> {
    Ok(Client::builder()
        .user_agent("chimera")
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(15))
        .build()?)
}

async fn get(client: &Client, target: Option<&str>) -> Result<Option<Value>> {
    let request = match target {
        Some(name) => client
            .get(format!("{API}/check"))
            .query(&[("target", name)]),
        None => client.get(format!("{API}/status")),
    };
    let mut response = request.send().await.map_err(reqwest::Error::without_url)?;
    if response.status() == StatusCode::TOO_MANY_REQUESTS {
        return Ok(None);
    }
    ensure!(
        response.status().is_success(),
        "CheburCheck HTTP {}",
        response.status()
    );
    let mut bytes = vec![];
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(
            bytes.len() + chunk.len() <= 2 * 1024 * 1024,
            "CheburCheck response > 2 MiB"
        );
        bytes.extend_from_slice(&chunk);
    }
    let data: Value = serde_json::from_slice(&bytes)?;
    ensure!(data.is_object(), "CheburCheck: expected JSON object");
    Ok(Some(data))
}

pub(super) async fn status(force: bool) -> Result<Value> {
    if !force
        && let Some((at, data)) = STATUS.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        && at.elapsed() < STATUS_TTL
    {
        return Ok(data.clone());
    }
    let raw = get(&client()?, None)
        .await?
        .ok_or_else(|| anyhow::anyhow!("CheburCheck HTTP 429"))?;
    let data = json!({
        "version": raw["version"],
        "domain_count": raw["domain_count"],
        "v4_count": raw["v4_count"],
        "last_update": raw["last_update"],
    });
    *STATUS.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), data.clone()));
    Ok(data)
}

pub(super) async fn check(ctx: &Context, client: &Client, target: &str) -> Result<Value> {
    ensure!(
        !target.is_empty(),
        "{}",
        ctx.tr("err.cheburcheck.empty_domain")
    );
    retry(target, Duration::from_millis(1500), async || {
        get(client, Some(target)).await
    })
    .await
}

async fn retry(
    target: &str,
    delay: Duration,
    mut request: impl AsyncFnMut() -> Result<Option<Value>>,
) -> Result<Value> {
    for attempt in 0..3 {
        if attempt != 0 {
            tokio::time::sleep(delay * attempt).await;
        }
        if let Some(data) = request().await? {
            // An error object from a broken upstream isn't evidence of accessibility.
            ensure!(data["blocked"].is_boolean(), "CheburCheck: missing blocked");
            return Ok(shape(target, &data));
        }
    }
    Ok(json!({"target":target, "status":"rate", "blocked":null}))
}

fn complaints(raw: &Value) -> Value {
    let mut total = 0u64;
    let mut days = Vec::new();
    for row in raw.as_array().into_iter().flatten() {
        let Some(date) = row["date"].as_str().filter(|s| !s.is_empty()) else {
            continue;
        };
        let count = row["count"]
            .as_u64()
            .or_else(|| row["count"].as_str()?.parse().ok())
            .unwrap_or_default();
        total = total.saturating_add(count);
        days.push(json!({"date":date, "count":count}));
    }
    if days.is_empty() {
        Value::Null
    } else {
        json!({"total":total,"days":days})
    }
}

fn shape(target: &str, data: &Value) -> Value {
    let geo = &data["geo"];
    let country = ["location", "country_code"]
        .into_iter()
        .filter_map(|k| geo[k].as_str().map(str::trim))
        .find(|s| !s.is_empty() && *s != "-");
    let geo = if country.is_some() || !geo["organisation"].is_null() || !geo["asn"].is_null() {
        json!({"country":country,"org":geo["organisation"],"asn":geo["asn"]})
    } else {
        Value::Null
    };
    let cdn: Vec<_> = data["cdn_providers"]
        .as_object()
        .into_iter()
        .flat_map(|m| m.keys())
        .collect();
    let array = |key: &str| data[key].as_array().map(Vec::as_slice).unwrap_or_default();
    let blocked = data["blocked"] == true;
    json!({
        "target":target, "type":data["target_type"],
        "status": if blocked {"blocked"}else{"free"}, "blocked":blocked,
        "rkn_domain":data["rkn_domain"],"ips":array("ips"), "subnets":array("blocked_subnets"),
        "cdn":cdn, "geo":geo, "rank":data["whitelist"]["rank"], "last_ok":data["whitelist"]["last_ok"],
        "ptr":array("reverse_lookup"), "complaints":complaints(&data["complaints"])
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn limited_queries_retry_twice_but_never_count_as_free() {
        let mut calls = 0;
        let result = retry("site.example", Duration::ZERO, async || {
            calls += 1;
            Ok(None)
        })
        .await
        .unwrap();
        assert_eq!(calls, 3);
        assert_eq!(
            result,
            json!({"target":"site.example","status":"rate","blocked":null})
        );
        let mut data = [None, Some(json!({"blocked":true}))].into_iter();
        let recovered = retry("site.example", Duration::ZERO, async || {
            Ok(data.next().unwrap())
        })
        .await
        .unwrap();
        assert_eq!(recovered["status"], "blocked");
        let bad = retry("site.example", Duration::ZERO, async || {
            Ok(Some(json!({"message":"offline"})))
        })
        .await;
        assert!(bad.is_err());
    }

    #[test]
    fn report_includes_daily_complaints_and_provider_keys() {
        let data = shape(
            "site.example",
            &json!({
                "blocked":false, "geo":{"location":" - ","organisation":"Org","asn":123},
                "cdn_providers":{"Cloudflare":{}}, "whitelist":{"rank":5},
                "complaints":[{"date":"2026-10-19","count":2},{"count":42},null,
                               {"date":"2026-10-20","count":0},{"date":"2026-10-18","count":"3"}]
            }),
        );
        assert_eq!(data["status"], "free");
        assert_eq!(data["complaints"]["total"], 5);
        assert_eq!(
            data["complaints"]["days"][0],
            json!({"date":"2026-10-19","count":2})
        );
        assert_eq!(data["complaints"]["days"].as_array().unwrap().len(), 3);
        assert_eq!(data["cdn"], json!(["Cloudflare"]));
        assert_eq!(data["geo"], json!({"country":null,"org":"Org","asn":123}));
        assert_eq!(data["rank"], 5);
    }
    #[test]
    fn sparse_report_has_consistent_optionals() {
        let row = shape(
            "site.example",
            &json!({"blocked":true, "complaints":[{"count":1}]}),
        );
        assert_eq!(row["status"], "blocked");
        for key in ["geo", "complaints", "rank", "last_ok"] {
            assert!(row[key].is_null())
        }
        for key in ["cdn", "subnets", "ips", "ptr"] {
            assert_eq!(row[key], json!([]))
        }
    }
}
