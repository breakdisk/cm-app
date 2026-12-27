//! The two guards against sending a campaign twice, and the skipped count,
//! against a real database, in a scratch database of their own. Skipped locally without DATABASE_URL, fatal
//! in CI.

use logisticos_marketing::domain::entities::{
    Campaign, CampaignStatus, Channel, MessageTemplate, TargetingRule,
};
use logisticos_marketing::domain::repositories::CampaignRepository;
use logisticos_marketing::infrastructure::db::PgCampaignRepository;
use logisticos_types::TenantId;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::PgPool;
use uuid::Uuid;

struct Scratch {
    admin: PgPool,
    name:  String,
    pool:  PgPool,
}

impl Scratch {
    async fn create() -> Option<Self> {
        let Ok(url) = std::env::var("DATABASE_URL") else {
            assert!(std::env::var("CI").is_err(), "DATABASE_URL is unset while CI is set");
            eprintln!("skipping: DATABASE_URL not set");
            return None;
        };
        let base: PgConnectOptions = url.parse().expect("DATABASE_URL parses");
        let admin = PgPoolOptions::new()
            .max_connections(1)
            .connect_with(base.clone())
            .await
            .expect("connect admin");
        let name = format!("mkt_{}", Uuid::new_v4().simple());
        sqlx::query(&format!(r#"CREATE DATABASE "{name}""#))
            .execute(&admin)
            .await
            .expect("create scratch database");
        let pool = PgPoolOptions::new()
            .max_connections(8)
            .after_connect(|conn, _meta| Box::pin(async move {
                sqlx::query("SET search_path TO marketing, public").execute(&mut *conn).await?;
                Ok(())
            }))
            .connect_with(base.database(&name))
            .await
            .expect("connect scratch");
        logisticos_common::migrations::run(&pool, "marketing", &sqlx::migrate!("./migrations"))
            .await
            .expect("migrate marketing");
        Some(Self { admin, name, pool })
    }

    async fn drop_database(self) {
        self.pool.close().await;
        sqlx::query(&format!(r#"DROP DATABASE "{}" WITH (FORCE)"#, self.name))
            .execute(&self.admin)
            .await
            .expect("drop scratch database");
    }
}

fn campaign() -> Campaign {
    Campaign::new(
        TenantId::new(),
        "Once".into(),
        None,
        Channel::Sms,
        MessageTemplate { template_id: "t".into(), subject: None, variables: serde_json::json!({}) },
        TargetingRule {
            min_clv_score: None,
            last_active_days: None,
            customer_ids: vec![],
            segment_id: None,
            recipients: vec![],
            estimated_reach: 0,
        },
        Uuid::new_v4(),
    )
}

#[tokio::test]
async fn only_one_of_two_activations_moves_the_campaign_to_sending() {
    let Some(db) = Scratch::create().await else { return };
    let repo = PgCampaignRepository::new(db.pool.clone());
    let draft = campaign();
    repo.save(&draft).await.expect("save");
    let mut sending = draft.clone();
    sending.activate().expect("activate");

    let (a, b) = tokio::join!(
        repo.save_if_status(&sending, &CampaignStatus::Draft),
        repo.save_if_status(&sending, &CampaignStatus::Draft),
    );

    assert_eq!(
        u8::from(a.expect("first")) + u8::from(b.expect("second")),
        1,
    );
    let stored = repo.find_by_id(&draft.id).await.expect("find").expect("exists");
    assert_eq!(stored.status, CampaignStatus::Sending);
    assert!(stored.sent_at.is_some());
    db.drop_database().await;
}

#[tokio::test]
async fn the_skipped_count_is_kept() {
    let Some(db) = Scratch::create().await else { return };
    let repo = PgCampaignRepository::new(db.pool.clone());
    let mut done = campaign();
    repo.save(&done).await.expect("save");
    done.complete(1, 1, 0, 2);
    repo.save(&done).await.expect("save again");

    let stored = repo.find_by_id(&done.id).await.expect("find").expect("exists");
    assert_eq!((stored.total_sent, stored.total_skipped), (1, 2));
    db.drop_database().await;
}

#[tokio::test]
async fn a_trigger_key_is_claimed_once_per_campaign_until_released() {
    let Some(db) = Scratch::create().await else { return };
    let repo = PgCampaignRepository::new(db.pool.clone());
    let (one, other) = (campaign(), campaign());
    let key = Uuid::new_v4();

    let (a, b) = tokio::join!(repo.claim_trigger(&one, key), repo.claim_trigger(&one, key));
    assert_eq!(u8::from(a.expect("first")) + u8::from(b.expect("second")), 1);
    assert!(repo.claim_trigger(&other, key).await.expect("other campaign"));
    assert!(repo.claim_trigger(&one, Uuid::new_v4()).await.expect("other key"));

    repo.release_trigger(&one, key).await.expect("release");
    assert!(repo.claim_trigger(&one, key).await.expect("after release"));
    assert!(!repo.claim_trigger(&other, key).await.expect("release is per campaign"));
    db.drop_database().await;
}
