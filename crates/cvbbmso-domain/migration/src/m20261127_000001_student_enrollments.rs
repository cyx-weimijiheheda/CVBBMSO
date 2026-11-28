use sea_orm_migration::prelude::*;
use sea_query::extension::sqlite::SqliteExpr;

#[derive(DeriveMigrationName)]
pub(super) struct Migration;

const ENROLLMENTS: &str = "student_enrollments";

#[sea_orm_migration::async_trait::async_trait]
impl MigrationTrait for Migration {
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        let student_number = Expr::col("student_number");
        manager
            .create_table(
                Table::create()
                    .table(ENROLLMENTS)
                    .col(ColumnDef::new("exam_id").text().not_null())
                    .col(
                        ColumnDef::new("student_number").text().not_null().check(
                            Func::char_length(student_number.clone())
                                .between(1, 20)
                                .and(student_number.glob("*[^0-9]*").not()),
                        ),
                    )
                    .col(ColumnDef::new("oj_user_id").integer())
                    .col(
                        ColumnDef::new("enrolled")
                            .integer()
                            .not_null()
                            .check(Expr::col("enrolled").is_in([0, 1])),
                    )
                    .primary_key(Index::create().col("exam_id").col("student_number"))
                    .index(Index::create().col("exam_id").col("oj_user_id").unique())
                    .foreign_key(
                        ForeignKey::create()
                            .from(ENROLLMENTS, "exam_id")
                            .to("exams", "exam_id")
                            .on_delete(ForeignKeyAction::Cascade),
                    )
                    .take(),
            )
            .await?;
        manager
            .create_index(
                Index::create()
                    .name("idx_student_enrollments_number")
                    .table(ENROLLMENTS)
                    .col("student_number")
                    .take(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .drop_table(Table::drop().table(ENROLLMENTS).take())
            .await
    }
}
