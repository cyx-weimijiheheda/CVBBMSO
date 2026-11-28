use std::sync::Arc;

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

const EVENTS: &str = "events";
const EVENTS_NEXT: &str = "events_next";
const EVENT_COLUMNS: [&str; 5] = ["exam_id", "oj_user_id", "seq", "event", "received_at"];

#[sea_orm_migration::async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        rebuild(manager, true).await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_events_received_at")
                    .table(EVENTS)
                    .col("exam_id")
                    .col("oj_user_id")
                    .col(("received_at", IndexOrder::Desc))
                    .col(("seq", IndexOrder::Desc))
                    .take(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        rebuild(manager, false).await
    }
}

async fn rebuild(manager: &SchemaManager<'_>, with_write_id: bool) -> Result<(), DbErr> {
    let mut table = Table::create();
    table.table(EVENTS_NEXT);
    let mut student_key = Index::create();
    student_key.col("exam_id").col("oj_user_id").col("seq");
    if with_write_id {
        table
            .col(ColumnDef::new("write_id").integer().primary_key())
            .index(student_key.unique());
    } else {
        table.primary_key(&mut student_key);
    }
    manager
        .create_table(
            table
                .col(ColumnDef::new("exam_id").text().not_null())
                .col(
                    ColumnDef::new("oj_user_id")
                        .integer()
                        .not_null()
                        .check(Expr::col("oj_user_id").gt(0)),
                )
                .col(
                    ColumnDef::new("seq").integer().not_null().check(
                        Func::cust("typeof")
                            .arg(Expr::col("seq"))
                            .eq("integer")
                            .and(Expr::col("seq").gte(1)),
                    ),
                )
                .col(ColumnDef::new("event").text().not_null())
                .col(ColumnDef::new("received_at").text().not_null())
                .foreign_key(
                    ForeignKey::create()
                        .from(EVENTS_NEXT, ("exam_id", "oj_user_id"))
                        .to("student_runtimes", ("exam_id", "oj_user_id")),
                )
                .take(),
        )
        .await?;

    let mut copy = Query::insert();
    copy.into_table(EVENTS_NEXT)
        .columns(EVENT_COLUMNS)
        .select_from(Query::select().columns(EVENT_COLUMNS).from(EVENTS).take())
        .map_err(|source| DbErr::TryIntoErr {
            from: "event selection",
            into: "event copy",
            source: Arc::new(source),
        })?;
    manager.execute(copy).await?;
    manager
        .drop_table(Table::drop().table(EVENTS).take())
        .await?;
    manager
        .rename_table(Table::rename().table(EVENTS_NEXT, EVENTS).take())
        .await
}
