//! Shared set-up for the consumer tests: a real invoice table, an in-process
//! broker and a database that refuses one write.

use std::sync::Arc;

use chrono::NaiveDate;
use logisticos_events::producer::KafkaProducer;
use logisticos_types::{
    awb::{Awb, ServiceCode, TenantCode},
    invoice::InvoiceType,
};
use rdkafka::{
    mocking::MockCluster,
    producer::{DefaultProducerContext, FutureProducer, FutureRecord},
    ClientConfig,
};
use sqlx::PgPool;
use uuid::Uuid;

use crate::application::services::{
    invoice_service::InvoiceSequenceSource, InvoiceService, MarketplaceSaleService,
};
use crate::domain::repositories::{ShipmentBillingDto, ShipmentBillingSource};
use crate::infrastructure::db::{MarketplaceLedgerRepo, PgInvoiceRepository, PgPaymentIntentRepository};

pub async fn pool() -> Option<PgPool> {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        assert!(
            std::env::var("CI").is_err(),
            "DATABASE_URL is unset while CI is set; these tests must not be skipped here."
        );
        eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
        return None;
    };
    Some(PgPool::connect(&url).await.expect("connect"))
}

/// Random, so numbers do not collide with rows left by earlier runs.
struct RandomSequence;

#[async_trait::async_trait]
impl InvoiceSequenceSource for RandomSequence {
    async fn next_sequence(&self, _t: InvoiceType, _c: &str, _p: NaiveDate) -> anyhow::Result<u32> {
        Ok(u32::try_from(Uuid::new_v4().as_u128() % 99_999).unwrap_or(0) + 1)
    }
}

struct NoBilling;

#[async_trait::async_trait]
impl ShipmentBillingSource for NoBilling {
    async fn fetch(&self, _id: Uuid) -> anyhow::Result<ShipmentBillingDto> {
        anyhow::bail!("not used by these consumers")
    }
}

pub struct Broker {
    /// Held so the broker lives as long as the test.
    _cluster: MockCluster<'static, DefaultProducerContext>,
    pub addr:    String,
}

impl Broker {
    pub fn start(topics: &[&str]) -> Self {
        let cluster = MockCluster::new(1).expect("mock broker");
        for t in topics {
            cluster.create_topic(t, 1, 1).expect("topic");
        }
        let addr = cluster.bootstrap_servers();
        Self { _cluster: cluster, addr }
    }

    pub async fn publish(&self, topic: &str, payload: &[u8]) {
        let producer: FutureProducer =
            ClientConfig::new().set("bootstrap.servers", &self.addr).create().expect("producer");
        producer
            .send(FutureRecord::to(topic).key("k").payload(payload), std::time::Duration::from_secs(5))
            .await
            .expect("publish");
    }
}

pub fn invoice_service(pool: &PgPool, brokers: &str) -> Arc<InvoiceService> {
    invoice_service_billed(pool, brokers, Arc::new(NoBilling))
}

pub fn invoice_service_billed(
    pool: &PgPool,
    brokers: &str,
    billing: Arc<dyn ShipmentBillingSource>,
) -> Arc<InvoiceService> {
    Arc::new(InvoiceService::new(
        Arc::new(PgInvoiceRepository::new(pool.clone())),
        Arc::new(KafkaProducer::new(brokers).expect("producer")),
        Arc::new(RandomSequence),
        billing,
    ))
}

/// For events of shipments nobody paid by card, so nothing else is asked.
pub fn no_card_sales(pool: &PgPool, invoices: Arc<InvoiceService>) -> Arc<MarketplaceSaleService> {
    Arc::new(MarketplaceSaleService::new(
        Arc::new(PgPaymentIntentRepository::new(pool.clone())),
        None,
        Arc::new(NoBilling),
        MarketplaceLedgerRepo::new(pool.clone()),
        invoices,
    ))
}

pub fn awb() -> String {
    let code = TenantCode::new("TST").expect("tenant code");
    let n = u32::try_from(Uuid::new_v4().as_u128() % 9_000_000).unwrap_or(0) + 1;
    Awb::generate(&code, ServiceCode::Standard, n).as_str().to_owned()
}

/// Makes the next matching write to `payments.invoices` fail, once. A sequence
/// is not rolled back with the failed statement, which is what makes it once.
pub struct FailOnce {
    name: String,
}

impl FailOnce {
    pub async fn on_invoice(pool: &PgPool, op: &str, merchant_id: Uuid) -> Self {
        let name = format!("fail_once_{}", Uuid::new_v4().simple());
        for sql in [
            format!("CREATE SEQUENCE payments.{name}"),
            format!(
                "CREATE FUNCTION payments.{name}() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
                 IF NEW.merchant_id = '{merchant_id}' AND nextval('payments.{name}') = 1 THEN \
                 RAISE EXCEPTION 'connection lost'; END IF; RETURN NEW; END $$"
            ),
            format!(
                "CREATE TRIGGER {name} BEFORE {op} ON payments.invoices \
                 FOR EACH ROW EXECUTE FUNCTION payments.{name}()"
            ),
        ] {
            sqlx::query(&sql).execute(pool).await.expect("trigger");
        }
        Self { name }
    }

    pub async fn remove(self, pool: &PgPool) {
        let name = self.name;
        for sql in [
            format!("DROP TRIGGER {name} ON payments.invoices"),
            format!("DROP FUNCTION payments.{name}()"),
            format!("DROP SEQUENCE payments.{name}"),
        ] {
            sqlx::query(&sql).execute(pool).await.expect("cleanup");
        }
    }
}
