//! Who holds a job: only that driver may open its proof. Against a real
//! database.
//!
//! Needs Postgres with driver-ops' migrations applied. Skipped locally when
//! DATABASE_URL is unset; fatal in CI.

use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_driver_ops::domain::entities::TaskType;
use logisticos_driver_ops::domain::repositories::TaskRepository;
use logisticos_driver_ops::infrastructure::db::PgTaskRepository;

async fn pool() -> Option<PgPool> {
    match std::env::var("DATABASE_URL") {
        Ok(url) => Some(PgPoolOptions::new().max_connections(4).connect(&url).await.expect("connect")),
        Err(_) => {
            assert!(
                std::env::var("CI").is_err(),
                "DATABASE_URL is unset while CI is set: Postgres provisioning failed."
            );
            eprintln!("skipping: DATABASE_URL not set (this is fatal when CI is set)");
            None
        }
    }
}

async fn driver(pool: &PgPool, tenant: Uuid) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO driver_ops.drivers (id, tenant_id, user_id, first_name, last_name, phone)
         VALUES ($1, $2, $1, 'T', 'D', '+630000000')",
    )
    .bind(id)
    .bind(tenant)
    .execute(pool)
    .await
    .expect("seed driver");
    id
}

struct Task {
    id: Uuid,
    route: Uuid,
}

async fn task(pool: &PgPool, driver: Uuid, shipment: Uuid, leg: &str, status: &str) -> Task {
    let route = Uuid::new_v4();
    let id = sqlx::query_scalar(
        "INSERT INTO driver_ops.tasks
            (driver_id, route_id, shipment_id, task_type, sequence, status, address_line1, city,
             customer_name, customer_phone)
         VALUES ($1, $2, $3, $4, 1, $5, 'a', 'b', 'c', 'p')
         RETURNING id",
    )
    .bind(driver)
    .bind(route)
    .bind(shipment)
    .bind(leg)
    .bind(status)
    .fetch_one(pool)
    .await
    .expect("seed task");
    Task { id, route }
}

async fn dropped(pool: &PgPool, tenant: Uuid, driver: Uuid, shipment: Uuid, route: Uuid) {
    sqlx::query(
        "INSERT INTO driver_ops.job_drops (tenant_id, driver_id, route_id, shipment_id, reason_code)
         VALUES ($1, $2, $3, $4, 'other')",
    )
    .bind(tenant)
    .bind(driver)
    .bind(route)
    .bind(shipment)
    .execute(pool)
    .await
    .expect("seed drop");
}

struct Job {
    pool: PgPool,
    repo: PgTaskRepository,
    tenant: Uuid,
    driver: Uuid,
    shipment: Uuid,
}

impl Job {
    async fn new() -> Option<Self> {
        let pool = pool().await?;
        let tenant = Uuid::new_v4();
        let driver = driver(&pool, tenant).await;
        let repo = PgTaskRepository::new(pool.clone());
        Some(Self { pool, repo, tenant, driver, shipment: Uuid::new_v4() })
    }

    async fn delivery(&self, status: &str) -> Task {
        task(&self.pool, self.driver, self.shipment, "delivery", status).await
    }

    async fn holds(&self, task_id: Option<Uuid>) -> bool {
        self.repo
            .driver_holds_job(self.tenant, self.driver, self.shipment, TaskType::Delivery, task_id)
            .await
            .expect("query")
    }
}

#[tokio::test]
async fn a_live_or_completed_task_holds_the_job() {
    for status in ["pending", "in_progress", "completed"] {
        let Some(job) = Job::new().await else { return };
        let t = job.delivery(status).await;
        assert!(job.holds(None).await, "{status}");
        assert!(job.holds(Some(t.id)).await, "{status}");
    }
}

#[tokio::test]
async fn an_ended_task_still_holds_the_job_until_another_driver_takes_it() {
    for ended in ["failed", "cancelled", "skipped"] {
        for theirs in ["pending", "in_progress", "completed"] {
            let Some(job) = Job::new().await else { return };
            let t = job.delivery(ended).await;
            assert!(job.holds(Some(t.id)).await, "{ended} alone");

            let other = driver(&job.pool, job.tenant).await;
            task(&job.pool, other, job.shipment, "delivery", theirs).await;
            assert!(!job.holds(Some(t.id)).await, "{ended}, another driver {theirs}");
            assert!(!job.holds(None).await, "{ended}, another driver {theirs}");
        }
    }
}

#[tokio::test]
async fn another_drivers_ended_task_or_other_leg_takes_nothing_over() {
    let Some(job) = Job::new().await else { return };
    job.delivery("failed").await;
    for status in ["failed", "cancelled", "skipped"] {
        let other = driver(&job.pool, job.tenant).await;
        task(&job.pool, other, job.shipment, "delivery", status).await;
    }
    let other = driver(&job.pool, job.tenant).await;
    task(&job.pool, other, job.shipment, "pickup", "pending").await;
    assert!(job.holds(None).await);
}

#[tokio::test]
async fn a_dropped_job_is_no_longer_held() {
    let Some(job) = Job::new().await else { return };
    let t = job.delivery("cancelled").await;
    // A drop of an earlier assignment (another route) does not count.
    dropped(&job.pool, job.tenant, job.driver, job.shipment, Uuid::new_v4()).await;
    assert!(job.holds(None).await);
    dropped(&job.pool, job.tenant, job.driver, job.shipment, t.route).await;
    assert!(!job.holds(None).await);
    assert!(!job.holds(Some(t.id)).await);

    // Assigned again after the drop.
    job.delivery("pending").await;
    assert!(job.holds(None).await);
}

#[tokio::test]
async fn only_the_driver_leg_tenant_and_task_named_hold_it() {
    let Some(job) = Job::new().await else { return };
    let t = job.delivery("pending").await;
    let holds = |tenant, driver, shipment, leg, task_id| {
        let repo = &job.repo;
        async move { repo.driver_holds_job(tenant, driver, shipment, leg, task_id).await.expect("query") }
    };
    let (tenant, mine, shipment) = (job.tenant, job.driver, job.shipment);
    assert!(holds(tenant, mine, shipment, TaskType::Delivery, Some(t.id)).await);

    let other = driver(&job.pool, tenant).await;
    assert!(!holds(tenant, other, shipment, TaskType::Delivery, None).await, "never held it");
    assert!(!holds(tenant, other, shipment, TaskType::Delivery, Some(t.id)).await, "another driver's task");
    assert!(!holds(tenant, mine, shipment, TaskType::Pickup, None).await, "wrong leg");
    assert!(!holds(Uuid::new_v4(), mine, shipment, TaskType::Delivery, None).await, "wrong tenant");
    assert!(!holds(tenant, mine, Uuid::new_v4(), TaskType::Delivery, None).await, "wrong shipment");

    let elsewhere = task(&job.pool, mine, Uuid::new_v4(), "delivery", "pending").await;
    assert!(!holds(tenant, mine, shipment, TaskType::Delivery, Some(elsewhere.id)).await, "task of another shipment");
}

#[tokio::test]
async fn the_pickup_leg_is_held_by_its_own_task() {
    let Some(job) = Job::new().await else { return };
    task(&job.pool, job.driver, job.shipment, "pickup", "in_progress").await;
    let pickup = job.repo
        .driver_holds_job(job.tenant, job.driver, job.shipment, TaskType::Pickup, None)
        .await
        .expect("query");
    assert!(pickup);
    assert!(!job.holds(None).await, "not the delivery");
}
