use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

const PROFILES: &str = "student_profiles";

#[sea_orm_migration::async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .create_table(
                Table::create()
                    .table(PROFILES)
                    .col(
                        ColumnDef::new("oj_user_id")
                            .integer()
                            .primary_key()
                            .check(Expr::col("oj_user_id").gt(0)),
                    )
                    .col(ColumnDef::new("student_number").text())
                    .col(ColumnDef::new("nickname").text())
                    .take(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("student_runtimes_by_user")
                    .table("student_runtimes")
                    .col("oj_user_id")
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_index(
                Index::drop()
                    .name("student_runtimes_by_user")
                    .table("student_runtimes")
                    .to_owned(),
            )
            .await?;
        manager
            .drop_table(Table::drop().table(PROFILES).take())
            .await
    }
}
