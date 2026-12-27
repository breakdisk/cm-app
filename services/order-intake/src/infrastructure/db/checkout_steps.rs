//! The steps of checkouts, and the counts made of them.

use serde::Serialize;
use sqlx::{PgPool, Row};
use uuid::Uuid;

/// Every screen that counts its checkouts; the summary lists each one.
pub const SCREENS: [&str; 4] = ["packing_order", "box_ready", "box_booking", "parcel_booking"];
/// How far back the summary looks.
const SUMMARY_DAYS: i32 = 30;
/// Steps older than this are dropped.
const KEPT_DAYS: i32 = 180;

pub struct NewStep<'a> {
    pub checkout_id: Uuid,
    pub screen: &'a str,
    pub step: &'a str,
    pub offer: &'a str,
    pub currency: Option<&'a str>,
    pub total_cents: Option<i64>,
}

/// A repeat stores nothing. An opened checkout also drops what is too old.
pub async fn record(pool: &PgPool, tenant_id: Uuid, s: &NewStep<'_>) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO order_intake.checkout_steps
             (tenant_id, checkout_id, screen, step, offer, currency, total_cents)
         VALUES ($1, $2, $3, $4, $5, $6, $7)
         ON CONFLICT (tenant_id, checkout_id, step, offer) DO NOTHING",
    )
    .bind(tenant_id)
    .bind(s.checkout_id)
    .bind(s.screen)
    .bind(s.step)
    .bind(s.offer)
    .bind(s.currency)
    .bind(s.total_cents)
    .execute(pool)
    .await?;
    if s.step == "opened" {
        sqlx::query("DELETE FROM order_intake.checkout_steps WHERE at < NOW() - make_interval(days => $1)")
            .bind(KEPT_DAYS)
            .execute(pool)
            .await?;
    }
    Ok(())
}

#[derive(Debug, Serialize)]
pub struct Summary {
    pub days: i32,
    pub screens: Vec<ScreenSummary>,
}

#[derive(Debug, Serialize)]
pub struct ScreenSummary {
    pub screen: &'static str,
    pub opened: i64,
    pub ordered: i64,
    pub averages: Vec<Average>,
}

/// The orders that came with a total, per currency.
#[derive(Debug, Serialize)]
pub struct Average {
    pub currency: String,
    pub orders: i64,
    pub average_cents: i64,
}

pub async fn summary(pool: &PgPool, tenant_id: Uuid) -> sqlx::Result<Summary> {
    let opened = sqlx::query(
        "SELECT screen, COUNT(DISTINCT checkout_id) AS opened
           FROM order_intake.checkout_steps
          WHERE tenant_id = $1 AND step = 'opened' AND at >= NOW() - make_interval(days => $2)
          GROUP BY screen",
    )
    .bind(tenant_id)
    .bind(SUMMARY_DAYS)
    .fetch_all(pool)
    .await?;
    // One order per checkout, and only of a checkout also opened in the window.
    let ordered = sqlx::query(
        "WITH recent AS (
             SELECT checkout_id, screen, step, currency, total_cents, at
               FROM order_intake.checkout_steps
              WHERE tenant_id = $1 AND step IN ('opened', 'ordered') AND at >= NOW() - make_interval(days => $2)
         ), orders AS (
             SELECT DISTINCT ON (o.screen, o.checkout_id) o.screen, o.currency, o.total_cents
               FROM recent o
               JOIN recent p ON p.checkout_id = o.checkout_id AND p.screen = o.screen AND p.step = 'opened'
              WHERE o.step = 'ordered'
              ORDER BY o.screen, o.checkout_id, o.at
         )
         SELECT screen, currency, COUNT(*) AS ordered, COUNT(total_cents) AS priced,
                ROUND(AVG(total_cents))::bigint AS average_cents
           FROM orders
          GROUP BY screen, currency
          ORDER BY screen, currency",
    )
    .bind(tenant_id)
    .bind(SUMMARY_DAYS)
    .fetch_all(pool)
    .await?;

    let mut screens: Vec<ScreenSummary> = SCREENS
        .iter()
        .map(|&screen| ScreenSummary { screen, opened: 0, ordered: 0, averages: Vec::new() })
        .collect();
    for row in opened {
        let screen: String = row.try_get("screen")?;
        if let Some(s) = screens.iter_mut().find(|s| s.screen == screen) {
            s.opened = row.try_get("opened")?;
        }
    }
    for row in ordered {
        let screen: String = row.try_get("screen")?;
        let Some(s) = screens.iter_mut().find(|s| s.screen == screen) else { continue };
        s.ordered += row.try_get::<i64, _>("ordered")?;
        let currency: Option<String> = row.try_get("currency")?;
        let average: Option<i64> = row.try_get("average_cents")?;
        if let (Some(currency), Some(average_cents)) = (currency, average) {
            s.averages.push(Average { currency, orders: row.try_get("priced")?, average_cents });
        }
    }
    Ok(Summary { days: SUMMARY_DAYS, screens })
}
