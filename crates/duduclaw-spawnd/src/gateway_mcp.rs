//! Gateway reader of the root's exact-runtime and per-run MCP publications.
//! This module never publishes files or turns installation flags into receipts.
use duduclaw_isolation::{execution::{RunHandle, RuntimeKind}, ids::{EmployeeId, Sha256Digest}};
use duduclaw_mcp_boundary::{config::{FdInheritanceReceipt, ProjectionReceipt, RuntimeBridgeRegistry,
    BridgePlan, DeliveryProof, RuntimeRegistration}, VerificationError};
use crate::installed::{ExecutableRecord, GatewayPublication, McpRunReceipt, RuntimeRecord};

pub struct InstalledRuntimeRegistry { generation: Sha256Digest, gateway_gid: u32 }
impl InstalledRuntimeRegistry {
    /// The gateway compares this generation with F's authenticated live probe.
    /// A generation change requires boot composition again, never silent reuse.
    pub fn new(generation: Sha256Digest, gateway_gid: u32) -> Result<Self, VerificationError> {
        if generation.0 == [0; 32] { return Err(VerificationError::Invalid); }
        let value = Self { generation, gateway_gid };
        value.publication()?;
        Ok(value)
    }
    fn publication(&self) -> Result<GatewayPublication, VerificationError> {
        let publication = GatewayPublication::read(self.gateway_gid).map_err(|_| VerificationError::Unavailable)?;
        if publication.generation != self.generation { return Err(VerificationError::BindingMismatch); }
        Ok(publication)
    }
}
pub(crate) fn record_plan(record: &RuntimeRecord) -> Result<BridgePlan, VerificationError> {
    let acceptance = record.mcp_acceptance.as_ref().ok_or(VerificationError::Unavailable)?;
    let digest = match record.executable {
        ExecutableRecord::Elf { digest, .. } => digest,
        // A script identity must cover both interpreter and script. The current
        // receipt has one binary digest, so it cannot attest that combination.
        ExecutableRecord::Script { .. } => return Err(VerificationError::Unavailable),
    };
    if !record.mcp { return Err(VerificationError::Unavailable); }
    let value = RuntimeRegistration { runtime: record.runtime.clone(), version: record.pinned_version.as_str().into(),
        runtime_digest: digest, bridge_digest: acceptance.bridge_digest,
        bridge_executable: "/runtime/duduclaw-mcp-bridge".into() };
    acceptance.plan(value).map_err(|_| VerificationError::BindingMismatch)
}
impl RuntimeBridgeRegistry for InstalledRuntimeRegistry {
    fn registration(&self, runtime: &RuntimeKind) -> Result<RuntimeRegistration, VerificationError> {
        Ok(self.plan(runtime)?.registration().clone())
    }
    fn plan(&self, runtime: &RuntimeKind) -> Result<BridgePlan, VerificationError> {
        let publication = self.publication()?;
        let mut matches = publication.runtimes.iter().filter(|record| record.runtime == *runtime);
        let record = matches.next().ok_or(VerificationError::Unavailable)?;
        if matches.next().is_some() { return Err(VerificationError::BindingMismatch); }
        record_plan(record)
    }
    fn publish_for_run(&self, run: RunHandle, employee: EmployeeId, projection: &BridgePlan)
        -> Result<ProjectionReceipt, VerificationError> {
        let publication = self.publication()?;
        let policy = publication.policy().map_err(|_| VerificationError::Unavailable)?;
        let (runtime, launch) = policy.derive(employee, &projection.registration().runtime, projection.registration().runtime == RuntimeKind::Grok)
            .map_err(|_| VerificationError::BindingMismatch)?;
        let record = publication.runtimes.iter().find(|record| record.profile == runtime.profile)
            .ok_or(VerificationError::Unavailable)?;
        if record_plan(record)? != *projection || launch.delivery.sealed_stdin != projection.sealed_stdin() { return Err(VerificationError::BindingMismatch); }
        let receipt = McpRunReceipt::read(run, self.gateway_gid).map_err(|_| VerificationError::Unavailable)?;
        if record.mcp_acceptance.as_ref() != Some(&receipt.acceptance) { return Err(VerificationError::BindingMismatch); }
        checked_receipt(self.generation, run, employee, projection, receipt)
    }
}
fn checked_receipt(generation: Sha256Digest, run: RunHandle, employee: EmployeeId,
    projection: &BridgePlan, receipt: McpRunReceipt) -> Result<ProjectionReceipt, VerificationError> {
    let expected = projection.registration();
    if !receipt.valid_delivery() || receipt.generation != generation || receipt.run != run || receipt.employee != employee
        || receipt.runtime != expected.runtime || receipt.runtime_version != expected.version
        || receipt.runtime_digest != expected.runtime_digest || receipt.bridge_digest != expected.bridge_digest
        || receipt.projection_digest != projection.digest() || receipt.projection_mount_id == 0
        || !receipt.recursive_readonly || !receipt.root_owned_ancestors {
        return Err(VerificationError::BindingMismatch);
    }
    let verified = receipt.acceptance.plan(expected.clone()).map_err(|_| VerificationError::BindingMismatch)?;
    if &verified != projection { return Err(VerificationError::BindingMismatch); }
    Ok(ProjectionReceipt { run, employee, projection_digest: receipt.projection_digest,
        recursive_readonly: receipt.recursive_readonly, root_owned_ancestors: receipt.root_owned_ancestors,
        delivery: match projection {
            BridgePlan::SocketV2(_) => DeliveryProof::SocketV2 {
                bridge_ns_pid: receipt.bridge_ns_pid.ok_or(VerificationError::BindingMismatch)?,
                transcript_digest: receipt.acceptance.transcript_digest,
            },
            BridgePlan::Inherited(_) => DeliveryProof::Inherited(FdInheritanceReceipt { registration: expected.clone(), projection_digest: receipt.projection_digest,
            inherited_fd: receipt.acceptance.inherited_fd.ok_or(VerificationError::BindingMismatch)?, initializes_mcp: receipt.acceptance.initialize_exit == 0,
            survives_parent_exec: receipt.acceptance.parent_exec_exit == 0,
            survives_mcp_child_exec: receipt.acceptance.mcp_child_exec_exit == 0,
            config_is_exclusive: receipt.acceptance.exclusive_config_exit == 0 }),
        } })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::installed::{McpAcceptance, ClaudeDelivery};
    use duduclaw_mcp_boundary::config::{runtime_projection, ClaudeBridgeV2};
    use duduclaw_isolation::ids::RunId;
    fn fixture() -> (BridgePlan, McpRunReceipt) {
        let registration = RuntimeRegistration { runtime: RuntimeKind::Claude, version: "pinned-test-version".into(),
            runtime_digest: Sha256Digest([1; 32]), bridge_digest: Sha256Digest([2; 32]),
            bridge_executable: "/runtime/duduclaw-mcp-bridge".into() };
        let projection = runtime_projection(registration.clone()).unwrap();
        let acceptance = McpAcceptance { runtime: registration.runtime.clone(), version: registration.version.clone(),
            runtime_digest: registration.runtime_digest, bridge_digest: registration.bridge_digest,
            projection_digest: projection.digest(), inherited_fd: Some(3), delivery: None, initialize_exit: 0, parent_exec_exit: 0,
            mcp_child_exec_exit: 0, exclusive_config_exit: 0, transcript_digest: Sha256Digest([3; 32]), launch_policy_digest: Sha256Digest([4; 32]) };
        let receipt = McpRunReceipt { bridge_ns_pid: None, version: 1, generation: Sha256Digest([4; 32]), boot_id: "fixture".into(),
            checked_boottime_ms: 1, run: RunHandle(RunId([5; 16])), employee: EmployeeId([6; 16]),
            runtime: registration.runtime, runtime_version: registration.version, runtime_digest: registration.runtime_digest,
            bridge_digest: registration.bridge_digest, projection_digest: projection.digest(), projection_mount_id: 7,
            recursive_readonly: true, root_owned_ancestors: true, acceptance };
        (BridgePlan::Inherited(projection), receipt)
    }
    #[test]
    fn root_receipt_binds_generation_employee_run_bytes_and_real_mount() {
        let (projection, receipt) = fixture();
        let check = |r| checked_receipt(receipt.generation, receipt.run, receipt.employee, &projection, r);
        assert!(check(receipt.clone()).is_ok());
        let mut bad = receipt.clone(); bad.generation.0[0] ^= 1; assert!(check(bad).is_err());
        let mut bad = receipt.clone(); bad.employee.0[0] ^= 1; assert!(check(bad).is_err());
        let mut bad = receipt.clone(); bad.run.0.0[0] ^= 1; assert!(check(bad).is_err());
        let mut bad = receipt.clone(); bad.projection_digest.0[0] ^= 1; assert!(check(bad).is_err());
        let mut bad = receipt.clone(); bad.projection_mount_id = 0; assert!(check(bad).is_err());
        let mut bad = receipt.clone(); bad.acceptance.mcp_child_exec_exit = 1; assert!(check(bad).is_err());
        let mut bad = receipt.clone(); bad.acceptance.transcript_digest = Sha256Digest([0; 32]); assert!(check(bad).is_err());
    }
    #[test]
    fn claude_v2_binds_real_bridge_to_one_run_and_one_mode() {
        let (legacy, mut receipt) = fixture();
        let mut registration = legacy.registration().clone();
        registration.version = duduclaw_isolation::claude_bridge::VERSION.into();
        receipt.runtime_version = registration.version.clone();
        receipt.acceptance.version = registration.version.clone();
        let plan = BridgePlan::SocketV2(ClaudeBridgeV2::new(registration).unwrap());
        receipt.acceptance.delivery = Some(ClaudeDelivery::SocketV2);
        receipt.acceptance.inherited_fd = None;
        receipt.version = 2;
        receipt.bridge_ns_pid = Some(15);
        receipt.projection_digest = plan.digest();
        receipt.acceptance.projection_digest = plan.digest();
        let check = |r| checked_receipt(receipt.generation, receipt.run, receipt.employee, &plan, r);
        assert!(matches!(check(receipt.clone()).unwrap().delivery, DeliveryProof::SocketV2 { bridge_ns_pid: 15, .. }));
        assert!(checked_receipt(receipt.generation, receipt.run, receipt.employee, &legacy, receipt.clone()).is_err());
        for pid in [None, Some(0), Some(1), Some(4_194_305)] {
            let mut bad = receipt.clone(); bad.bridge_ns_pid = pid; assert!(check(bad).is_err());
        }
        let mut bad = receipt.clone(); bad.version = 1; assert!(check(bad).is_err());
        let mut bad = receipt.clone(); bad.acceptance.inherited_fd = Some(3); assert!(check(bad).is_err());
        let mut bad = receipt.clone(); bad.generation.0[0] ^= 1; assert!(check(bad).is_err());
        let mut bad = receipt.clone(); bad.employee.0[0] ^= 1; assert!(check(bad).is_err());
        let mut bad = receipt.clone(); bad.run.0.0[0] ^= 1; assert!(check(bad).is_err());
        let mut json = serde_json::to_value(&receipt).unwrap();
        json["bridge_ns_pid"] = serde_json::Value::Null;
        assert!(serde_json::from_value::<McpRunReceipt>(json).is_err());
    }
}
