//! An expired credential never authenticates a product request. Poll with a
//! key-bound proof on the existing join transport, including after restart.
use super::*;
use crate::device_network::client::{JoinRequestReceipt, JoinStatus};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RejoinResponse {
    hub_id: String,
    device_id: String,
    status: RejoinStatus,
    receipt: Option<JoinRequestReceipt>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum RejoinStatus {
    Current,
    Expired,
    Pending,
    Approved,
}

impl DeviceState {
    pub(super) fn locally_expired(&self) -> bool {
        self.settings.device_id.is_some()
            && self
                .settings
                .expires_at_ms
                .as_deref()
                .and_then(canonical_revision)
                .is_some_and(|expiry| {
                    expiry != 0
                        && std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .is_ok_and(|t| t.as_millis() >= u128::from(expiry))
                })
    }
}

impl DeviceNetworkService {
    pub(super) async fn refresh_rejoin(
        &self,
        expected: Option<(&str, &str)>,
    ) -> Result<DeviceNetworkProjection, DeviceError> {
        // Match reset/import lock order. Only a click may send a new request.
        let execution = self.inner.execution.lane.lock().await;
        let lane = self.inner.lane.lock().await;
        let (shared, identity, settings, generation) = {
            let state = self
                .inner
                .state
                .lock()
                .map_err(|_| DeviceError::Unavailable)?;
            if let Some((revision, generation)) = expected {
                state.check(revision, generation)?;
                if state.status != "membership_expired" {
                    return Err(DeviceError::ConnectionChanged);
                }
            }
            if state.closing
                || !state.locally_expired()
                || state.status == "active"
                || state.status == "disconnected"
            {
                return Ok(self.projection_without_lock(state));
            }
            (
                state.shared.clone(),
                state.identity.clone().ok_or(DeviceError::InvalidIdentity)?,
                state.settings.clone(),
                state.generation,
            )
        };
        if self.connection_locally_retired()? {
            return Err(DeviceError::Revoked);
        }
        let hub = settings
            .hub_id
            .as_deref()
            .ok_or(DeviceError::InvalidIdentity)?;
        let device = settings
            .device_id
            .as_deref()
            .ok_or(DeviceError::InvalidIdentity)?;
        let sha = settings
            .certificate_sha256
            .as_deref()
            .ok_or(DeviceError::InvalidIdentity)?;
        let expiry = settings
            .expires_at_ms
            .as_deref()
            .and_then(canonical_revision)
            .ok_or(DeviceError::InvalidIdentity)?;
        let client =
            DeviceClient::new_from(&shared, None, String::new(), settings.receiver.bind_ip)?;
        let check = async {
            let ip = client.route_ip().await?;
            let proof = |purpose: &str| {
                identity.signed_request(ip, format!("moyAI {purpose} {hub} {device} {sha}"))
            };
            let mut response: RejoinResponse = client
                .rejoin(&proof("check-rejoin")?, false, expiry)
                .await?;
            if response.hub_id != hub || response.device_id != device {
                return Err(DeviceError::InvalidResponse);
            }
            if expected.is_some() && matches!(response.status, RejoinStatus::Expired) {
                self.pause_for_rejoin(false).await?;
                response = client.rejoin(&proof("rejoin")?, true, expiry).await?;
                if response.hub_id != hub || response.device_id != device {
                    return Err(DeviceError::InvalidResponse);
                }
            }
            match response.status {
                RejoinStatus::Current => Err(DeviceError::Unavailable),
                RejoinStatus::Expired => Ok(Some("membership_expired")),
                RejoinStatus::Pending => Ok(Some("rejoining")),
                RejoinStatus::Approved => {
                    let receipt = response.receipt.ok_or(DeviceError::InvalidResponse)?;
                    if receipt.hub_id != hub {
                        return Err(DeviceError::InvalidResponse);
                    }
                    let proof =
                        identity.join_proof(ip, hub, &receipt.request_id, &receipt.challenge)?;
                    let result = client.join_status(&receipt.request_id, &proof).await?;
                    if result.hub_id != hub
                        || result.request_id != receipt.request_id
                        || result.status != JoinStatus::Approved
                    {
                        return Err(DeviceError::InvalidResponse);
                    }
                    let certificate = result.certificate.ok_or(DeviceError::InvalidResponse)?;
                    if certificate.hub_id != hub
                        || certificate.device_id != device
                        || certificate.certificate_sha256 == sha
                        || certificate.expires_at_ms <= expiry
                        || !crate::device_network::identity::certificate_covers_ip(
                            &certificate.certificate_pem,
                            ip,
                        )?
                    {
                        return Err(DeviceError::InvalidResponse);
                    }
                    self.pause_for_rejoin(true).await?;
                    self.adopt_receipt(
                        certificate,
                        &shared,
                        &identity,
                        &generation.to_string(),
                        None,
                    )?;
                    Ok(None)
                }
            }
        }
        .await;
        let state_update = match check {
            Ok(None) => {
                drop(lane);
                drop(execution);
                self.start_heartbeat();
                return self.refresh_connected().await;
            }
            Ok(Some(status)) => (status, None),
            Err(DeviceError::RejoinUnsupported) => ("rejoin_unsupported", None),
            Err(DeviceError::Revoked) => ("revoked", None),
            Err(DeviceError::Stopped) => ("stopped", None),
            Err(e) => ("error", Some(e)),
        };
        let mut state = self
            .inner
            .state
            .lock()
            .map_err(|_| DeviceError::Unavailable)?;
        state.check(&settings.revision, &generation.to_string())?;
        (state.status, state.error) = state_update;
        state.client = None;
        self.inner
            .jobs
            .set_network_accepting(state.settings.receiver.profile_id, false);
        Ok(self.projection_without_lock(state))
    }
}
