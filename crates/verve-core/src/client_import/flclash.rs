//! Parser for FlClash (v0.8.x JSON and v0.9.x+ SQLite live directory / `backup.zip`).

use crate::error::CoreError;

use super::common::ReadContext;
use super::{ClientImportPlan, ImportClient};

pub(super) fn read_plan(
    client: ImportClient,
    _ctx: &mut ReadContext<'_>,
) -> Result<ClientImportPlan, CoreError> {
    Err(CoreError::InvalidInput(format!(
        "{} import is not implemented yet",
        client.display_name()
    )))
}
