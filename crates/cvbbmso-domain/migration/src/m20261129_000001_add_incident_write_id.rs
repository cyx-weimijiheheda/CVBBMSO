use std::sync::Arc;

use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

const INCIDENTS: &str = "incidents";
const INCIDENTS_NEXT: &str = "incidents_next";
const INCIDENT_COLUMNS: [&str; 6] = [
    "incident_id",
    "exam_id",
    "oj_user_id",
    "kind",
    "occurred_at",
    "detail",
];

#[sea_orm_migration::async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        rebuild(manager, true).await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        rebuild(manager, false).await
    }
}

async fn rebuild(manager: &SchemaManager<'_>, with_write_id: bool) -> Result<(), DbErr> {
    let mut table = Table::create();
    table.table(INCIDENTS_NEXT);
    let mut incident_id = ColumnDef::new("incident_id");
    incident_id.text().not_null();
    let (source_id, target_id) = if with_write_id {
        table.col(
            ColumnDef::new("write_id")
                .integer()
                .primary_key()
                .auto_increment(),
        );
        incident_id.unique_key();
        ("rowid", "write_id")
    } else {
        incident_id.primary_key();
        ("write_id", "rowid")
    };
    manager
        .create_table(
            table
                .col(incident_id)
                .col(ColumnDef::new("exam_id").text().not_null())
                .col(
                    ColumnDef::new("oj_user_id")
                        .integer()
                        .not_null()
                        .check(Expr::col("oj_user_id").gt(0)),
                )
                .col(ColumnDef::new("kind").text().not_null())
                .col(ColumnDef::new("occurred_at").text().not_null())
                .col(ColumnDef::new("detail").text())
                .foreign_key(
                    ForeignKey::create()
                        .from(INCIDENTS_NEXT, ("exam_id", "oj_user_id"))
                        .to("student_runtimes", ("exam_id", "oj_user_id")),
                )
                .take(),
        )
        .await?;

    // Preserve the insertion order used to match connection losses with restorations.
    let mut copy = Query::insert();
    copy.into_table(INCIDENTS_NEXT)
        .columns(std::iter::once(target_id).chain(INCIDENT_COLUMNS))
        .select_from(
            Query::select()
                .columns(std::iter::once(source_id).chain(INCIDENT_COLUMNS))
                .from(INCIDENTS)
                .take(),
        )
        .map_err(|source| DbErr::TryIntoErr {
            from: "incident selection",
            into: "incident copy",
            source: Arc::new(source),
        })?;
    manager.execute(copy).await?;
    manager
        .drop_table(Table::drop().table(INCIDENTS).take())
        .await?;
    manager
        .rename_table(Table::rename().table(INCIDENTS_NEXT, INCIDENTS).take())
        .await?;

    for (name, filter) in [
        ("incidents_by_exam_time", None),
        ("incidents_by_student_time", Some("oj_user_id")),
        ("incidents_by_kind_time", Some("kind")),
    ] {
        let mut index = Index::create();
        index.name(name).table(INCIDENTS).col("exam_id");
        if let Some(filter) = filter {
            index.col(filter);
        }
        manager
            .create_index(index.col("occurred_at").col("incident_id").take())
            .await?;
    }
    Ok(())
}
