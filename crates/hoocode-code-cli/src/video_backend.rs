//! The `Video` tool's provider calls (`hoocode_ai_registry::videos`) with the session's
//! credentials, read for every call.

use std::sync::Arc;

use hoocode_ai_registry::videos;
use hoocode_ai_types::{AbortSignal, Model, SignedUrl, VideoCost, VideoError, VideoRequest};
use hoocode_code_models::{AuthLookup, ModelRegistry};
use hoocode_code_tool_image::video::{Pending, VideoBackend};

pub(crate) struct HttpVideoBackend {
    pub(crate) registry: Arc<ModelRegistry>,
    pub(crate) auth: Arc<dyn AuthLookup + Send + Sync>,
}

impl HttpVideoBackend {
    fn endpoint(&self, model: Model) -> Result<videos::Endpoint, VideoError> {
        let request = self
            .registry
            .get_api_key_and_headers(&model, self.auth.as_ref())
            .map_err(VideoError::refused)?;
        let api_key = request
            .api_key
            .or_else(|| hoocode_ai_env::get_env_api_key(&model.provider))
            .ok_or_else(|| {
                VideoError::refused(format!("No API key for provider: {}", model.provider))
            })?;
        Ok(videos::Endpoint {
            model,
            api_key,
            headers: request.headers.unwrap_or_default(),
        })
    }
}

impl VideoBackend for HttpVideoBackend {
    fn estimate(
        &self,
        model: Model,
        request: VideoRequest,
        image_to_video: bool,
    ) -> Pending<Option<VideoCost>> {
        let endpoint = self.endpoint(model);
        Box::pin(async move { videos::estimate(&endpoint?, &request, image_to_video).await })
    }

    fn create(
        &self,
        model: Model,
        request: VideoRequest,
        abort: AbortSignal,
    ) -> Pending<hoocode_ai_types::VideoJob> {
        let endpoint = self.endpoint(model);
        Box::pin(async move { videos::create(&endpoint?, request, &abort).await })
    }

    fn poll(&self, model: Model, job_id: String) -> Pending<hoocode_ai_types::VideoPoll> {
        let endpoint = self.endpoint(model);
        Box::pin(async move { videos::poll(&endpoint?, &job_id).await })
    }

    fn download(&self, url: SignedUrl) -> Pending<Vec<u8>> {
        Box::pin(async move { videos::download(&url).await })
    }
}
