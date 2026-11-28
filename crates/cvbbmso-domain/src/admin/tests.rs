use migration::{Migrator, MigratorTrait};
use sea_orm::{Database, Statement};

use super::*;

#[tokio::test]
async fn received_time_cursor_seeks_the_composite_index() {
    use event::Column;

    let database = Database::connect("sqlite::memory:").await.unwrap();
    Migrator::up(&database, None).await.unwrap();
    let query = event::Entity::find()
        .filter(Column::ExamId.eq("exam"))
        .filter(Column::OjUserId.eq(1))
        .filter(Column::WriteId.lte(100_000))
        .filter(received_before("2033-01-01T00:00:00.000000000Z".into(), 10))
        .order_by_desc(Column::ReceivedAt)
        .order_by_desc(Column::Seq)
        .limit(EVENT_PAGE_SIZE as u64 + 1)
        .build(DbBackend::Sqlite);
    let plan = database
        .query_all_raw(Statement::from_sql_and_values(
            DbBackend::Sqlite,
            format!("EXPLAIN QUERY PLAN {}", query.sql),
            query.values.unwrap().0,
        ))
        .await
        .unwrap()
        .into_iter()
        .map(|row| row.try_get_by_index::<String>(3).unwrap())
        .collect::<Vec<_>>()
        .join(" | ");
    assert!(plan.contains("idx_events_received_at"), "{plan}");
    assert!(plan.contains("(received_at,seq)<"), "{plan}");
}
