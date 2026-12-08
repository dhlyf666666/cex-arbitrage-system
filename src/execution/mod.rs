pub mod coordinator;
pub mod live;
pub mod paper;
pub mod portfolio;

use async_trait::async_trait;

use crate::types::{LegExecutionResult, OrderRequest};

#[async_trait]
pub trait ExchangeExecutor: Send + Sync {
    async fn execute_order(&self, leg_index: usize, req: OrderRequest) -> LegExecutionResult;
}
