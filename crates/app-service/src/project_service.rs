use std::collections::{HashMap, HashSet};

use app_core::{
    dto::{
        content_dto::ContentDto, metadata_dto::MetadataDto, project_content_dto::ProjectContentDto,
        project_dto::ProjectDto, projects_dto::ProjectsDto, spotlight_dto::SpotlightDto,
    },
    mapper::project_mapper::to_view,
    optimization::ImageOptimization,
    project::{project_repository::DynIProjectRepository, project_service::IProjectService},
    spotlight::spotlight_repository::DynISpotlightRepository,
    storage::storage_repository::DynIStorageRepository,
    view::{
        content_view::ContentView, project_view::ProjectView,
        project_with_thumbnail_view::ProjectWithThumbnailView, projects_view::ProjectsView,
        spotlight_view::SpotlightView,
    },
};
use app_error::Error;
use async_trait::async_trait;
use futures::future::join_all;
use tracing::{debug, warn};
use uuid::Uuid;

pub struct ProjectService {
    pub project_repository: DynIProjectRepository,
    pub storage_repository: DynIStorageRepository,
    pub spotlight_repository: DynISpotlightRepository,
    /// Name of the S3 bucket where all media is stored.
    bucket: String,
    media_processing: Option<app_core::optimization::DynMediaProcessing>,
}

impl ProjectService {
    pub fn new(
        project_repository: DynIProjectRepository,
        storage_repository: DynIStorageRepository,
        spotlight_repository: DynISpotlightRepository,
        bucket: String,
    ) -> Self {
        Self {
            project_repository,
            storage_repository,
            spotlight_repository,
            bucket,
            media_processing: None,
        }
    }

    pub fn with_media_processing(
        mut self,
        processing: app_core::optimization::DynMediaProcessing,
    ) -> Self {
        self.media_processing = Some(processing);
        self
    }

    async fn ensure_project_exists(&self, id: Uuid) -> Result<(), Error> {
        if !self.project_repository.project_exists(id).await? {
            return Err(Error::EntityNotFound(format!("project {id} not found")));
        }
        Ok(())
    }

    async fn batch_image_info(&self, ids: &[Uuid]) -> HashMap<Uuid, ImageOptimization> {
        if ids.is_empty() {
            return HashMap::new();
        }
        let Some(processing) = &self.media_processing else {
            return HashMap::new();
        };
        processing.images(ids).await.unwrap_or_default()
    }

    async fn cleanup_media(&self) {
        if let Some(processing) = &self.media_processing
            && let Err(error) = processing.cleanup(16).await
        {
            warn!(%error,"media cleanup remains queued");
        }
    }

    async fn resolve_url(&self, file_name: &str) -> Option<String> {
        match self
            .storage_repository
            .get_object_url(&self.bucket, file_name)
            .await
        {
            Ok(url) => Some(url),
            Err(e) => {
                warn!(bucket = %self.bucket, file = %file_name, error = ?e, "failed to resolve storage URL");
                None
            }
        }
    }

    async fn to_thumbnail_view(
        &self,
        thumbnail: Option<&ContentDto>,
        optimizations: &HashMap<Uuid, ImageOptimization>,
    ) -> Option<ContentView> {
        let photo = thumbnail?;
        let url = self.resolve_url(&photo.file_name).await;
        let mut view = ContentView::new(photo.id, photo.mime_type.clone(), url);
        view.optimization = photo.id.and_then(|id| optimizations.get(&id).cloned());
        Some(view)
    }

    async fn to_spotlight_view(
        &self,
        spotlight: &SpotlightDto,
        optimizations: &HashMap<Uuid, ImageOptimization>,
    ) -> Result<SpotlightView, Error> {
        let thumbnail = self
            .to_thumbnail_view(spotlight.thumbnail.as_ref(), optimizations)
            .await;

        Ok(SpotlightView::new(
            spotlight.id,
            spotlight.project_id,
            spotlight.adult,
            spotlight.metadata.clone(),
            spotlight.created_on,
            thumbnail,
        ))
    }

    async fn to_contents(
        &self,
        project_contents: &[ProjectContentDto],
        optimizations: &HashMap<Uuid, ImageOptimization>,
    ) -> Vec<ContentView> {
        let futures: Vec<_> = project_contents
            .iter()
            .filter_map(|dto| {
                dto.content.as_ref().map(|photo| {
                    let id = dto.id;
                    let mime_type = photo.mime_type.clone();
                    let file_name = photo.file_name.clone();
                    let details = photo.details.clone();
                    async move {
                        let url = self.resolve_url(&file_name).await;
                        let mut view = ContentView::new(id, mime_type, url);
                        view.optimization = id.and_then(|id| optimizations.get(&id).cloned());
                        if let Some(poster_id) = details.poster_id
                            && let Some(poster) = project_contents
                                .iter()
                                .find(|item| item.id == Some(poster_id))
                                .and_then(|item| item.content.as_ref())
                            && (poster
                                .mime_type
                                .as_deref()
                                .is_some_and(|mime| mime.starts_with("image/"))
                                || (poster.mime_type.is_none()
                                    && ["png", "jpg", "jpeg", "gif", "webp", "avif", "svg", "bmp"]
                                        .contains(
                                            &poster
                                                .file_name
                                                .rsplit('.')
                                                .next()
                                                .unwrap_or_default()
                                                .to_lowercase()
                                                .as_str(),
                                        )))
                        {
                            view.poster_url = self.resolve_url(&poster.file_name).await;
                        }
                        view.details = details;
                        view
                    }
                })
            })
            .collect();

        let mut contents = join_all(futures).await;
        contents.sort_by_key(|view| view.details.position);
        contents
    }
}

#[async_trait]
impl IProjectService for ProjectService {
    async fn create_project(&self, metadata: &MetadataDto) -> Result<ProjectView, Error> {
        debug!(title = ?metadata.title, "creating project");
        let project = self.project_repository.create(metadata).await?;
        Ok(to_view(&[], &project))
    }

    async fn add_project(
        &self,
        id: Uuid,
        file_name: String,
        mime_type: Option<String>,
        file: Vec<u8>,
    ) -> Result<ContentView, Error> {
        self.ensure_project_exists(id).await?;
        let key = format!("{}/{}", self.bucket, file_name);
        let content = ContentDto::new(None, self.bucket.clone(), key.clone(), mime_type);
        self.storage_repository
            .upload_file(&self.bucket, &key, file)
            .await?;
        let content_dto = match self
            .project_repository
            .add_project_content(id, &content)
            .await
        {
            Ok(dto) => dto,
            Err(err) => {
                if let Err(cleanup_err) = self
                    .storage_repository
                    .remove_object(&self.bucket, &key)
                    .await
                {
                    warn!(file = %key, error = ?cleanup_err, "failed to remove orphaned upload after DB failure");
                }
                return Err(err);
            }
        };
        let (url, mime_type) = match content_dto.content {
            Some(ref photo) => (
                self.resolve_url(&photo.file_name).await,
                photo.mime_type.clone(),
            ),
            None => (None, None),
        };
        Ok(ContentView::new(content_dto.id, mime_type, url))
    }

    async fn add_thumbnail_to_project(
        &self,
        id: Uuid,
        content_id: Uuid,
    ) -> Result<ContentView, Error> {
        self.ensure_project_exists(id).await?;
        let project_content = self
            .project_repository
            .get_projects_content_by_id(id, content_id)
            .await?
            .ok_or_else(|| {
                Error::EntityNotFound(format!("content {content_id} not found in project {id}"))
            })?;

        match project_content.content {
            Some(photo) => {
                let mut content = photo.clone();
                content.id = project_content.id;
                let thumbnail_saved = self
                    .project_repository
                    .add_project_thumbnail(id, &content)
                    .await?;
                let url = self
                    .storage_repository
                    .get_object_url(&self.bucket, &photo.file_name)
                    .await?;
                Ok(ContentView::new(
                    thumbnail_saved.id,
                    photo.mime_type,
                    Some(url),
                ))
            }
            None => Err(Error::ContentNotFoundButWasSave(
                "content record exists but has no associated file".to_string(),
            )),
        }
    }

    async fn update_project(&self, id: Uuid, project: &ProjectDto) -> Result<(), Error> {
        self.ensure_project_exists(id).await?;
        self.project_repository
            .update_project_entity(id, project)
            .await
    }

    async fn find_project(&self, id: Uuid) -> Result<ProjectView, Error> {
        let project_entity = self
            .project_repository
            .get_project_by_id(id)
            .await?
            .ok_or_else(|| Error::EntityNotFound(format!("project {id} not found")))?;

        let ids: Vec<Uuid> = project_entity
            .contents
            .iter()
            .filter_map(|item| item.id)
            .chain(project_entity.thumbnail.as_ref().and_then(|photo| photo.id))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let optimizations = self.batch_image_info(&ids).await;

        let mut project_view = ProjectView::from(project_entity.clone());
        let contents = self
            .to_contents(&project_entity.contents, &optimizations)
            .await;
        let thumbnail = self
            .to_thumbnail_view(project_entity.thumbnail.as_ref(), &optimizations)
            .await;

        project_view.contents = contents;
        project_view.thumbnail = thumbnail;
        Ok(project_view)
    }

    async fn delete_project(&self, id: Uuid) -> Result<(), Error> {
        self.ensure_project_exists(id).await?;
        let project_contents = self.project_repository.get_projects_contents(id).await?;
        self.project_repository.delete_project_by_id(id).await?;
        if self.media_processing.is_some() {
            self.cleanup_media().await;
            return Ok(());
        }

        for content_dto in project_contents {
            if let Some(content) = content_dto.content
                && let Err(e) = self
                    .storage_repository
                    .remove_object(&self.bucket, &content.file_name)
                    .await
            {
                // Log but don't fail — DB row is already deleted.
                warn!(file = %content.file_name, error = ?e, "failed to delete orphaned storage object");
            }
        }

        Ok(())
    }

    async fn delete_project_content(
        &self,
        project_id: Uuid,
        content_id: Uuid,
    ) -> Result<(), Error> {
        self.ensure_project_exists(project_id).await?;

        let content_dto = self
            .project_repository
            .get_projects_content_by_id(project_id, content_id)
            .await?
            .ok_or_else(|| Error::EntityNotFound(format!("content {content_id} not found")))?;

        if self.media_processing.is_some() {
            self.project_repository
                .delete_project_content_by_id(project_id, content_id)
                .await?;
            self.cleanup_media().await;
            return Ok(());
        }

        if let Some(ref content) = content_dto.content {
            self.storage_repository
                .remove_object(&self.bucket, &content.file_name)
                .await?;
        }

        // The thumbnail association has its own ID, distinct from the media ID.
        // Match its stored source file instead of querying by the association ID.
        for thumbnail in self
            .project_repository
            .get_projects_content_thumbnail(project_id)
            .await?
        {
            if thumbnail
                .content
                .as_ref()
                .zip(content_dto.content.as_ref())
                .is_some_and(|(cover, content)| cover.file_name == content.file_name)
                && let Some(thumb_id) = thumbnail.id
            {
                self.project_repository
                    .delete_thumbnail_by_id(project_id, thumb_id)
                    .await?;
            }
        }

        self.project_repository
            .delete_project_content_by_id(project_id, content_id)
            .await?;

        Ok(())
    }

    async fn get_portfolio_projects(&self) -> Result<Vec<ProjectView>, Error> {
        let projects = self.project_repository.get_projects().await?;

        let ids: Vec<Uuid> = projects
            .iter()
            .flat_map(|project| {
                project
                    .contents
                    .iter()
                    .filter_map(|item| item.id)
                    .chain(project.thumbnail.as_ref().and_then(|photo| photo.id))
            })
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let optimizations = self.batch_image_info(&ids).await;

        let futures: Vec<_> = projects
            .into_iter()
            .map(|data| {
                let optimizations = &optimizations;
                async move {
                    let contents = self.to_contents(&data.contents, optimizations).await;
                    let thumbnail_view = self
                        .to_thumbnail_view(data.thumbnail.as_ref(), optimizations)
                        .await;

                    ProjectView::new()
                        .id(data.id)
                        .description(data.description)
                        .metadata(data.metadata)
                        .visible(data.visible)
                        .adult(data.adult)
                        .created_on(data.created_on)
                        .updated_on(data.updated_on)
                        .thumbnail(thumbnail_view)
                        .contents(contents)
                }
            })
            .collect();

        Ok(join_all(futures).await)
    }

    async fn get_projects_with_filter(
        &self,
        page: i64,
        size: i64,
        is_adult: Option<bool>,
        is_visible: bool,
    ) -> Result<ProjectsView, Error> {
        let ProjectsDto {
            total_pages,
            projects,
            ..
        } = self
            .project_repository
            .get_projects_with_filter(page, size, is_adult, is_visible)
            .await?;

        let ids: Vec<Uuid> = projects
            .iter()
            .filter_map(|project| project.thumbnail.as_ref().and_then(|photo| photo.id))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let optimizations = self.batch_image_info(&ids).await;

        let futures: Vec<_> = projects
            .into_iter()
            .map(|data| {
                let optimizations = &optimizations;
                async move {
                    let thumbnail_view = self
                        .to_thumbnail_view(data.thumbnail.as_ref(), optimizations)
                        .await;

                    ProjectWithThumbnailView::new(
                        data.id,
                        data.metadata,
                        data.visible,
                        data.adult,
                        data.created_on,
                        data.updated_on,
                        thumbnail_view,
                    )
                }
            })
            .collect();

        Ok(ProjectsView::new(
            page,
            size,
            total_pages,
            join_all(futures).await,
        ))
    }

    async fn add_spotlight(&self, project_id: Uuid) -> Result<SpotlightView, Error> {
        self.ensure_project_exists(project_id).await?;
        let spotlight = self.spotlight_repository.add_spotlight(project_id).await?;
        let ids: Vec<Uuid> = spotlight
            .thumbnail
            .as_ref()
            .and_then(|photo| photo.id)
            .into_iter()
            .collect();
        let optimizations = self.batch_image_info(&ids).await;
        self.to_spotlight_view(&spotlight, &optimizations).await
    }

    async fn get_spotlight(
        &self,
        spotlight_id: Uuid,
        include_hidden: bool,
    ) -> Result<SpotlightView, Error> {
        let spotlight = self
            .spotlight_repository
            .get_spotlight(spotlight_id, include_hidden)
            .await?
            .ok_or_else(|| Error::EntityNotFound(format!("spotlight {spotlight_id} not found")))?;
        let ids: Vec<Uuid> = spotlight
            .thumbnail
            .as_ref()
            .and_then(|photo| photo.id)
            .into_iter()
            .collect();
        let optimizations = self.batch_image_info(&ids).await;
        self.to_spotlight_view(&spotlight, &optimizations).await
    }

    async fn get_spotlights(&self, include_hidden: bool) -> Result<Vec<SpotlightView>, Error> {
        let spotlights = self
            .spotlight_repository
            .get_spotlights(include_hidden)
            .await?;

        let ids: Vec<Uuid> = spotlights
            .iter()
            .filter_map(|spotlight| spotlight.thumbnail.as_ref().and_then(|photo| photo.id))
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        let optimizations = self.batch_image_info(&ids).await;

        let futures: Vec<_> = spotlights
            .iter()
            .map(|data| self.to_spotlight_view(data, &optimizations))
            .collect();

        let results = join_all(futures).await;
        Ok(results
            .into_iter()
            .filter_map(|r| {
                r.inspect_err(|e| warn!(error = ?e, "failed to build spotlight view"))
                    .ok()
            })
            .collect())
    }

    async fn delete_spotlight(&self, spotlight_id: Uuid) -> Result<(), Error> {
        self.spotlight_repository
            .delete_spotlight(spotlight_id)
            .await
    }
}
