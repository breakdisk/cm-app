//! A driver action that read a task before it was withdrawn must not bring it
//! back. Against a real database.
//!
//! Needs Postgres with driver-ops' migrations applied. Skipped locally when
//! DATABASE_URL is unset; fatal in CI.

use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

use logisticos_driver_ops::domain::entities::TaskStatus;
use logisticos_driver_ops::domain::repositories::{TaskRepository, TaskEnded};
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

async fn seed_task(pool: &PgPool) -> Uuid {
    let driver = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO driver_ops.drivers (id, tenant_id, user_id, first_name, last_name, phone)
         VALUES ($1, $2, $1, 'T', 'D', '+630000000')",
    )
    .bind(driver)
    .bind(Uuid::new_v4())
    .execute(pool)
    .await
    .expect("seed driver");
    sqlx::query_scalar(
        "INSERT INTO driver_ops.tasks
            (driver_id, route_id, shipment_id, task_type, sequence, address_line1, city,
             customer_name, customer_phone)
         VALUES ($1, gen_random_uuid(), gen_random_uuid(), 'delivery', 1, 'a', 'b', 'c', 'p')
         RETURNING id",
    )
    .bind(driver)
    .fetch_one(pool)
    .await
    .expect("seed task")
}

#[tokio::test]
async fn a_stale_save_cannot_revive_a_withdrawn_task() {
    let Some(pool) = pool().await else { return };
    let id = seed_task(&pool).await;
    let repo = PgTaskRepository::new(pool.clone());
    let mut stale = repo.find_by_id(id).await.expect("read").expect("task");

    sqlx::query("UPDATE driver_ops.tasks SET status = 'cancelled' WHERE id = $1")
        .bind(id).execute(&pool).await.expect("withdraw");

    stale.start_at(chrono::Utc::now());
    let err = repo.save(&stale).await.expect_err("refused");
    assert!(err.is::<TaskEnded>(), "{err:#}");
    let now = repo.find_by_id(id).await.expect("read").expect("task");
    assert_eq!(now.status, TaskStatus::Cancelled);
    assert!(now.started_at.is_none());
}

#[tokio::test]
async fn a_stale_save_cannot_change_how_a_task_ended() {
    let Some(pool) = pool().await else { return };
    let repo = PgTaskRepository::new(pool.clone());
    for ended in ["completed", "failed", "skipped"] {
        let id = seed_task(&pool).await;
        let mut stale = repo.find_by_id(id).await.expect("read").expect("task");
        sqlx::query("UPDATE driver_ops.tasks SET status = $2 WHERE id = $1")
            .bind(id).bind(ended).execute(&pool).await.expect("end");

        stale.fail("late".into());
        if ended == "failed" {
            stale.complete(None, None);
        }
        assert!(repo.save(&stale).await.expect_err(ended).is::<TaskEnded>());
        let status: String = sqlx::query_scalar("SELECT status FROM driver_ops.tasks WHERE id = $1")
            .bind(id).fetch_one(&pool).await.expect("status");
        assert_eq!(status, ended);
    }
}

#[tokio::test]
async fn an_open_task_still_saves_and_can_be_cancelled() {
    let Some(pool) = pool().await else { return };
    let id = seed_task(&pool).await;
    let repo = PgTaskRepository::new(pool.clone());
    let mut task = repo.find_by_id(id).await.expect("read").expect("task");
    task.start_at(chrono::Utc::now());
    repo.save(&task).await.expect("start");
    task.status = TaskStatus::Cancelled;
    repo.save(&task).await.expect("cancel");
    repo.save(&task).await.expect("cancel again");
}
