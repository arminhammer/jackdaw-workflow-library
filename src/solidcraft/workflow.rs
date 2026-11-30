//! Jackdaw tasks and workflows over the operations.

use jackdaw::prelude::*;

use super::error::SolidcraftError;
use super::ops;
use super::types::{
    BuildPartSpec, BuiltPart, ExportSpec, ExportedFile, ListToolsSpec, MeasureSpec, Measurement,
    Preview, RenderSpec, ToolList,
};

/// Jackdaw task that lists the server's tools.
///
/// # Errors
///
/// Returns a [`TaskError`] holding a [`SolidcraftError`].
#[task(name = "jwl.solidcraft_list_tools")]
pub async fn list_tools_task(spec: ListToolsSpec) -> Result<ToolList, TaskError> {
    ops::list_tools(&spec)
        .await
        .map_err(SolidcraftError::into_task_error)
}

/// Jackdaw task that builds, exports, measures and renders a part.
///
/// # Errors
///
/// Returns a [`TaskError`] holding a [`SolidcraftError`].
#[task(name = "jwl.solidcraft_build_part")]
pub async fn build_part_task(spec: BuildPartSpec) -> Result<BuiltPart, TaskError> {
    ops::build_part(&spec)
        .await
        .map_err(SolidcraftError::into_task_error)
}

/// Jackdaw task that exports a model.
///
/// # Errors
///
/// Returns a [`TaskError`] holding a [`SolidcraftError`].
#[task(name = "jwl.solidcraft_export")]
pub async fn export_model_task(spec: ExportSpec) -> Result<Vec<ExportedFile>, TaskError> {
    ops::export_model(&spec)
        .await
        .map_err(SolidcraftError::into_task_error)
}

/// Jackdaw task that measures a model.
///
/// # Errors
///
/// Returns a [`TaskError`] holding a [`SolidcraftError`].
#[task(name = "jwl.solidcraft_measure")]
pub async fn measure_model_task(spec: MeasureSpec) -> Result<Measurement, TaskError> {
    ops::measure_model(&spec)
        .await
        .map_err(SolidcraftError::into_task_error)
}

/// Jackdaw task that renders a model.
///
/// # Errors
///
/// Returns a [`TaskError`] holding a [`SolidcraftError`].
#[task(name = "jwl.solidcraft_render")]
pub async fn render_preview_task(spec: RenderSpec) -> Result<Preview, TaskError> {
    ops::render_preview(&spec)
        .await
        .map_err(SolidcraftError::into_task_error)
}

/// Durable workflow that lists the server's tools.
#[workflow(namespace = "jwl", name = "solidcraft-list-tools", version = "1.0.0")]
pub struct ListCadTools;

/// Durable workflow that builds a part from a script, then exports, measures and renders it.
#[workflow(namespace = "jwl", name = "solidcraft-build-part", version = "1.0.0")]
pub struct BuildPart;

/// Durable workflow that exports a model of a run folder.
#[workflow(namespace = "jwl", name = "solidcraft-export", version = "1.0.0")]
pub struct ExportModel;

/// Durable workflow that measures a model of a run folder.
#[workflow(namespace = "jwl", name = "solidcraft-measure", version = "1.0.0")]
pub struct MeasureModel;

/// Durable workflow that renders a model of a run folder.
#[workflow(namespace = "jwl", name = "solidcraft-render", version = "1.0.0")]
pub struct RenderPreview;

mod workflow_impls {
    #![allow(missing_docs)]
    use super::{
        BuildPart, BuildPartSpec, BuildPartTask, BuiltPart, ExportModel, ExportModelTask,
        ExportSpec, ExportedFile, ListCadTools, ListToolsSpec, ListToolsTask, MeasureModel,
        MeasureModelTask, MeasureSpec, Measurement, Preview, RenderPreview, RenderPreviewTask,
        RenderSpec, ToolList,
    };
    use jackdaw::prelude::*;

    #[workflow_methods]
    impl ListCadTools {
        /// Runs [`ListToolsTask`] with `spec`.
        #[run]
        pub async fn run(
            ctx: &mut WorkflowContext<Self>,
            spec: ListToolsSpec,
        ) -> WorkflowResult<ToolList> {
            ctx.call(ListToolsTask, &spec).await
        }
    }

    #[workflow_methods]
    impl BuildPart {
        /// Runs [`BuildPartTask`] with `spec`.
        #[run]
        pub async fn run(
            ctx: &mut WorkflowContext<Self>,
            spec: BuildPartSpec,
        ) -> WorkflowResult<BuiltPart> {
            ctx.call(BuildPartTask, &spec).await
        }
    }

    #[workflow_methods]
    impl ExportModel {
        /// Runs [`ExportModelTask`] with `spec`.
        #[run]
        pub async fn run(
            ctx: &mut WorkflowContext<Self>,
            spec: ExportSpec,
        ) -> WorkflowResult<Vec<ExportedFile>> {
            ctx.call(ExportModelTask, &spec).await
        }
    }

    #[workflow_methods]
    impl MeasureModel {
        /// Runs [`MeasureModelTask`] with `spec`.
        #[run]
        pub async fn run(
            ctx: &mut WorkflowContext<Self>,
            spec: MeasureSpec,
        ) -> WorkflowResult<Measurement> {
            ctx.call(MeasureModelTask, &spec).await
        }
    }

    #[workflow_methods]
    impl RenderPreview {
        /// Runs [`RenderPreviewTask`] with `spec`.
        #[run]
        pub async fn run(
            ctx: &mut WorkflowContext<Self>,
            spec: RenderSpec,
        ) -> WorkflowResult<Preview> {
            ctx.call(RenderPreviewTask, &spec).await
        }
    }
}

/// Registers all `solidcraft` tasks and workflows onto `builder`.
#[must_use]
pub fn register(builder: EngineBuilder) -> EngineBuilder {
    builder
        .task(ListToolsTask)
        .task(BuildPartTask)
        .task(ExportModelTask)
        .task(MeasureModelTask)
        .task(RenderPreviewTask)
        .workflow::<ListCadTools>()
        .workflow::<BuildPart>()
        .workflow::<ExportModel>()
        .workflow::<MeasureModel>()
        .workflow::<RenderPreview>()
}
