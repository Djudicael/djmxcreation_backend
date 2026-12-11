use std::sync::Arc;

use app_error::Error;
use async_trait::async_trait;

pub type DynIProjectService = Arc<dyn IProjectService + Send + Sync>;
use uuid::Uuid;

use crate::{
    dto::{metadata_dto::MetadataDto, project_dto::ProjectDto},
    view::{
        content_view::ContentView, project_view::ProjectView, projects_view::ProjectsView,
        spotlight_view::SpotlightView,
    },
};

#[async_trait]
pub trait IProjectService {
    async fn create_project(&self, metadata: &MetadataDto) -> Result<ProjectView, Error>;
    async fn add_project(
        &self,
        id: Uuid,
        file_name: String,
        mime_type: Option<String>,
        file: Vec<u8>,
    ) -> Result<ContentView, Error>;
    async fn add_thumbnail_to_project(
        &self,
        id: Uuid,
        content_id: Uuid,
    ) -> Result<ContentView, Error>;
    async fn update_project(&self, id: Uuid, project: &ProjectDto) -> Result<(), Error>;
    async fn find_project(&self, id: Uuid) -> Result<ProjectView, Error>;
    async fn delete_project(&self, id: Uuid) -> Result<(), Error>;
    async fn delete_project_content(&self, project_id: Uuid, content_id: Uuid)
    -> Result<(), Error>;
    async fn get_portfolio_projects(&self) -> Result<Vec<ProjectView>, Error>;
    async fn get_projects_with_filter(
        &self,
        page: i64,
        size: i64,
        is_adult: Option<bool>,
        is_visible: bool,
    ) -> Result<ProjectsView, Error>;
    async fn add_spotlight(&self, project_id: Uuid) -> Result<SpotlightView, Error>;
    async fn get_spotlight(
        &self,
        spotlight_id: Uuid,
        include_hidden: bool,
    ) -> Result<SpotlightView, Error>;
    async fn get_spotlights(&self, include_hidden: bool) -> Result<Vec<SpotlightView>, Error>;
    async fn delete_spotlight(&self, spotlight_id: Uuid) -> Result<(), Error>;
}
