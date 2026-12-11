use std::sync::Arc;

use app_error::Error;
use async_trait::async_trait;

pub type DynISpotlightRepository = Arc<dyn ISpotlightRepository + Send + Sync>;
use uuid::Uuid;

use crate::dto::spotlight_dto::SpotlightDto;

#[async_trait]
pub trait ISpotlightRepository {
    async fn add_spotlight(&self, project_id: Uuid) -> Result<SpotlightDto, Error>;
    async fn get_spotlights(&self, include_hidden: bool) -> Result<Vec<SpotlightDto>, Error>;
    async fn get_spotlight(
        &self,
        id: Uuid,
        include_hidden: bool,
    ) -> Result<Option<SpotlightDto>, Error>;
    async fn delete_spotlight(&self, id: Uuid) -> Result<(), Error>;
}
