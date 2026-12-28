// SPDX-License-Identifier: Apache-2.0
//! First-class [`CloudComputerTarget`] implementing [`WingsuitTarget`] for
//! Automater Cloud Computers (`guest` Xvfb/Xvnc containers) and Joined Remote
//! Machines (`computer:<id>`).
//!
//! Features:
//! - Unified remote capture + actuation over Automater's brokered HTTP/AINet transport
//! - Zero-knowledge vault secret typing (`Command::VaultSecret` -> `computer:secret`)
//! - Strict human-over-agent takeover fence (`Physical > RemoteHuman > Agent`)
//! - Parallel multi-machine execution with zero local `acting.lock` contention

use automater_std::err::Result;
use crate::BoxFuture;
use automater_json::{JsonDeserialize, JsonSerialize};
use std::sync::Mutex;

use crate::{
    grammar::Command,
    target::{
        ActionResult, ActionVerification, CaptureScope, ControlOwner, ExecutionMode, FrameEnvelope,
        SemanticTree, TargetCapabilities, TargetKind, VerificationState, VerifiedCommand,
        WingsuitTarget,
    },
};

#[derive(Clone, Debug, JsonSerialize, JsonDeserialize)]
#[json(rename_all = "camelCase")]
pub struct CloudRemoteConfig {
    pub computer_id: String,
    pub display_name: String,
    pub broker_base_url: String,
    pub bearer_token: Option<String>,
    pub supports_vault_secret: bool,
}

pub trait CloudTransport: Send + Sync {
    fn fetch_frame<'a>(&'a self, computer_id: &'a str) -> BoxFuture<'a, Result<Option<FrameEnvelope>>>;
    fn fetch_tree<'a>(&'a self, computer_id: &'a str) -> BoxFuture<'a, Result<SemanticTree>>;
    fn send_action<'a>(
        &'a self,
        computer_id: &'a str,
        cmd: &'a VerifiedCommand,
    ) -> BoxFuture<'a, Result<ActionResult>>;
    fn send_takeover<'a>(
        &'a self,
        computer_id: &'a str,
        owner: ControlOwner,
    ) -> BoxFuture<'a, Result<()>>;
    fn send_stop<'a>(&'a self, computer_id: &'a str) -> BoxFuture<'a, Result<()>>;
}

pub struct CloudComputerTarget<T: CloudTransport> {
    config: CloudRemoteConfig,
    transport: T,
    owner: Mutex<ControlOwner>,
}

impl<T: CloudTransport> CloudComputerTarget<T> {
    pub fn new(config: CloudRemoteConfig, transport: T) -> Self {
        Self {
            config,
            transport,
            owner: Mutex::new(ControlOwner::None),
        }
    }

    pub fn computer_id(&self) -> &str {
        &self.config.computer_id
    }
}

impl<T: CloudTransport + 'static> WingsuitTarget for CloudComputerTarget<T> {
    fn target_id(&self) -> &str {
        &self.config.computer_id
    }

    fn target_kind(&self) -> TargetKind {
        TargetKind::CloudComputer
    }

    fn capabilities(&self) -> TargetCapabilities {
        TargetCapabilities {
            screen_stream: true,
            accessibility_tree: true,
            background_act: true,
            drive_act: true,
            draw_overlay: true,
            vault_secret_typing: self.config.supports_vault_secret,
            semantic_dom: false,
            boss_ai_fleet: false,
            surface_panels: false,
        }
    }

    fn capture_latest_frame<'a>(
        &'a self,
        _scope: &'a CaptureScope,
    ) -> BoxFuture<'a, Result<Option<FrameEnvelope>>> {
        Box::pin(async move { self.transport.fetch_frame(&self.config.computer_id).await })
    }

    fn query_semantic_tree<'a>(&'a self) -> BoxFuture<'a, Result<SemanticTree>> {
        Box::pin(async move { self.transport.fetch_tree(&self.config.computer_id).await })
    }

    fn execute<'a>(&'a self, cmd: VerifiedCommand) -> BoxFuture<'a, Result<ActionResult>> {
        Box::pin(async move {
            if cmd.mode == ExecutionMode::Guide && cmd.command.is_mutating() {
                return Ok(ActionResult {
                    ok: false,
                    message: "guide mode refuses remote mutations".into(),
                    verification: ActionVerification {
                        state: VerificationState::Unverified,
                        reason: "guide_refused".into(),
                    },
                    elapsed_ms: 0,
                });
            }
            if cmd.mode == ExecutionMode::DryRun {
                return Ok(ActionResult {
                    ok: true,
                    message: format!("dry-run simulated on cloud computer {}", self.config.display_name),
                    verification: ActionVerification {
                        state: VerificationState::DryRunSimulated,
                        reason: "cloud_dry_run".into(),
                    },
                    elapsed_ms: 1,
                });
            }
            let owner = self.control_owner().await;
            if owner.blocks_agent() {
                return Ok(ActionResult {
                    ok: false,
                    message: "remote human holds takeover fence".into(),
                    verification: ActionVerification {
                        state: VerificationState::Unverified,
                        reason: "human_holds_control".into(),
                    },
                    elapsed_ms: 0,
                });
            }
            if matches!(cmd.command, Command::VaultSecret { .. }) && !self.config.supports_vault_secret {
                return Ok(ActionResult {
                    ok: false,
                    message: "target cloud computer does not support vault secret typing".into(),
                    verification: ActionVerification {
                        state: VerificationState::Unverified,
                        reason: "vault_unsupported".into(),
                    },
                    elapsed_ms: 0,
                });
            }
            self.transport.send_action(&self.config.computer_id, &cmd).await
        })
    }

    fn set_control_owner<'a>(&'a self, owner: ControlOwner) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            if let Ok(mut guard) = self.owner.lock() {
                *guard = owner;
            }
            self.transport.send_takeover(&self.config.computer_id, owner).await
        })
    }

    fn control_owner<'a>(&'a self) -> BoxFuture<'a, ControlOwner> {
        Box::pin(async move { self.owner.lock().map(|g| *g).unwrap_or(ControlOwner::None) })
    }

    fn stop_all<'a>(&'a self) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { self.transport.send_stop(&self.config.computer_id).await })
    }
}

/// Real HTTP broker transport targeting Automater's `/api/computers/:id` endpoints.
pub struct HttpCloudTransport {
    client: automater_std::http::Client,
    base_url: String,
    bearer_token: Option<String>,
}

impl HttpCloudTransport {
    pub fn new(base_url: impl Into<String>, bearer_token: Option<String>) -> Result<Self> {
        let client = automater_std::http::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()?;
        Ok(Self {
            client,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            bearer_token,
        })
    }

    fn auth(&self, req: automater_std::http::RequestBuilder) -> automater_std::http::RequestBuilder {
        match &self.bearer_token {
            Some(tok) => req.bearer_auth(tok),
            None => req,
        }
    }
}

impl CloudTransport for HttpCloudTransport {
    fn fetch_frame<'a>(&'a self, computer_id: &'a str) -> BoxFuture<'a, Result<Option<FrameEnvelope>>> {
        Box::pin(async move {
            let url = format!("{}/api/computers/{computer_id}/wingsuit/frame", self.base_url);
            let resp = self.auth(self.client.get(&url)).send().await?;
            if resp.status() == automater_std::http::StatusCode::NO_CONTENT {
                return Ok(None);
            }
            Ok(Some(resp.error_for_status()?.json().await?))
        })
    }

    fn fetch_tree<'a>(&'a self, computer_id: &'a str) -> BoxFuture<'a, Result<SemanticTree>> {
        Box::pin(async move {
            let url = format!("{}/api/computers/{computer_id}/wingsuit/tree", self.base_url);
            Ok(self.auth(self.client.get(&url)).send().await?.error_for_status()?.json().await?)
        })
    }

    fn send_action<'a>(
        &'a self,
        computer_id: &'a str,
        cmd: &'a VerifiedCommand,
    ) -> BoxFuture<'a, Result<ActionResult>> {
        Box::pin(async move {
            let url = format!("{}/api/computers/{computer_id}/wingsuit/act", self.base_url);
            Ok(self
                .auth(self.client.post(&url).json(cmd))
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?)
        })
    }

    fn send_takeover<'a>(
        &'a self,
        computer_id: &'a str,
        owner: ControlOwner,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = format!("{}/api/computers/{computer_id}/wingsuit/takeover", self.base_url);
            let _ = self
                .auth(self.client.post(&url).json(&automater_json::json!({"owner": owner})))
                .send()
                .await?
                .error_for_status()?;
            Ok(())
        })
    }

    fn send_stop<'a>(&'a self, computer_id: &'a str) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move {
            let url = format!("{}/api/computers/{computer_id}/wingsuit/stop", self.base_url);
            let _ = self.auth(self.client.post(&url)).send().await?.error_for_status()?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockCloud {
        actions: Mutex<Vec<Command>>,
    }

    impl CloudTransport for MockCloud {
        fn fetch_frame<'a>(&'a self, _id: &'a str) -> BoxFuture<'a, Result<Option<FrameEnvelope>>> {
            Box::pin(async move { Ok(None) })
        }
        fn fetch_tree<'a>(&'a self, _id: &'a str) -> BoxFuture<'a, Result<SemanticTree>> {
            Box::pin(async move { Ok(SemanticTree::default()) })
        }
        fn send_action<'a>(
            &'a self,
            _id: &'a str,
            cmd: &'a VerifiedCommand,
        ) -> BoxFuture<'a, Result<ActionResult>> {
            Box::pin(async move {
                self.actions.lock().unwrap().push(cmd.command.clone());
                Ok(ActionResult {
                    ok: true,
                    message: "cloud ok".into(),
                    verification: ActionVerification {
                        state: VerificationState::Verified,
                        reason: "cloud_mock".into(),
                    },
                    elapsed_ms: 12,
                })
            })
        }
        fn send_takeover<'a>(
            &'a self,
            _id: &'a str,
            _owner: ControlOwner,
        ) -> BoxFuture<'a, Result<()>> {
            Box::pin(async move { Ok(()) })
        }
        fn send_stop<'a>(&'a self, _id: &'a str) -> BoxFuture<'a, Result<()>> {
            Box::pin(async move { Ok(()) })
        }
    }

    #[test]
    fn cloud_target_honors_human_takeover_fence_and_vault_secret() {
        automater_std::async_rt::runtime::Runtime::new().unwrap().block_on(async {
        let target = CloudComputerTarget::new(
            CloudRemoteConfig {
                computer_id: "computer:staging-1".into(),
                display_name: "Staging Guest".into(),
                broker_base_url: "https://api.automater.ai".into(),
                bearer_token: None,
                supports_vault_secret: true,
            },
            MockCloud { actions: Mutex::new(Vec::new()) },
        );

        let secret_cmd = VerifiedCommand {
            command: Command::VaultSecret { secret_ref: "staging-admin-pw".into() },
            mode: ExecutionMode::Background,
            observation_id: None,
            ax_only: false,
        };
        assert!(target.execute(secret_cmd.clone()).await.unwrap().ok);

        // Remote human moves mouse in VNC -> takeover fence pauses Wingsuit immediately.
        target.set_control_owner(ControlOwner::RemoteHuman).await.unwrap();
        let blocked = target.execute(secret_cmd).await.unwrap();
        assert!(!blocked.ok);
        assert_eq!(blocked.verification.reason, "human_holds_control");
        });
    }
}
