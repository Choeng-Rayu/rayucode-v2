//! What the swarm board asks of the server.

use super::*;

impl RemoteConnection {
    async fn board_request(&mut self, request: impl FnOnce(u64) -> Request) -> Result<u64> {
        let id = self.next_request_id;
        self.next_request_id += 1;
        self.send_request(request(id)).await?;
        Ok(id)
    }

    /// Accept or reject the plan of the agent `proposer`.
    pub(crate) async fn answer_plan(
        &mut self,
        session_id: &str,
        proposer: &str,
        accept: bool,
    ) -> Result<u64> {
        let (session_id, proposer_session) = (session_id.to_string(), proposer.to_string());
        self.board_request(|id| match accept {
            true => Request::CommApprovePlan {
                id,
                session_id,
                proposer_session,
            },
            false => Request::CommRejectPlan {
                id,
                session_id,
                proposer_session,
                reason: None,
            },
        })
        .await
    }

    /// Let an agent that failed or is stuck go on, when the plan has no task for it.
    pub(crate) async fn let_agent_try_again(
        &mut self,
        session_id: &str,
        agent: &str,
    ) -> Result<u64> {
        let (session_id, agent) = (session_id.to_string(), agent.to_string());
        self.board_request(|id| Request::CommTaskControl {
            id,
            session_id,
            action: "retry".to_string(),
            task_id: String::new(),
            target_session: Some(agent),
            message: None,
        })
        .await
    }
}
