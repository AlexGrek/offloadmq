use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(TtsJobs::Table)
                    .add_column(ColumnDef::new(TtsJobs::Fishaudios2).json_binary())
                    .add_column(ColumnDef::new(TtsJobs::Reference).json_binary())
                    .add_column(ColumnDef::new(TtsJobs::BucketUid).text())
                    .to_owned(),
            )
            .await
    }

    async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
        manager
            .alter_table(
                Table::alter()
                    .table(TtsJobs::Table)
                    .drop_column(TtsJobs::Fishaudios2)
                    .drop_column(TtsJobs::Reference)
                    .drop_column(TtsJobs::BucketUid)
                    .to_owned(),
            )
            .await
    }
}

#[derive(DeriveIden)]
enum TtsJobs {
    Table,
    Fishaudios2,
    Reference,
    BucketUid,
}
