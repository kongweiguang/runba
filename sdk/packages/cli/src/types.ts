// @author kongweiguang

//! 公共类型定义：只描述 CLI 报告与宿主桥协议，协议字段本身复用 @runba/contracts。

import type { Manifest } from "@runba/contracts";

export interface ValidationIssueView {
  readonly code: string;
  readonly path: string;
  readonly message: string;
}

export interface ProjectInfo {
  readonly root: string;
  readonly manifestPath: string;
  readonly rawManifest: unknown;
  readonly manifest: Manifest;
}

export interface BuildArtifact {
  readonly role: "entry" | "instantEntry";
  readonly kind: "script" | "nsh";
  readonly source: string;
  readonly output: string;
  readonly bytes: number;
  readonly sha256: string;
}

export interface BuildResult {
  readonly project: ProjectInfo;
  readonly artifacts: readonly BuildArtifact[];
  readonly checks: readonly string[];
  readonly warnings: readonly string[];
}

export interface CheckReport {
  readonly ok: true;
  readonly command: "check";
  readonly plugin: {
    readonly id: string;
    readonly name: string;
    readonly version: string;
    readonly runtime: string;
  };
  readonly source: {
    readonly entry?: string;
    readonly instantEntry?: string;
  };
  readonly artifacts: readonly BuildArtifact[];
  readonly warnings: readonly string[];
  readonly checks: readonly string[];
}

export interface TestReport {
  readonly ok: true;
  readonly command: "test";
  readonly plugin: {
    readonly id: string;
    readonly version: string;
    readonly runtime: string;
  };
  readonly checks: readonly {
    readonly name: string;
    readonly ok: boolean;
    readonly detail?: string;
  }[];
  readonly userTests: {
    readonly files: readonly string[];
    readonly executed: boolean;
  };
  readonly userTestOutput?: string;
  readonly artifact: {
    readonly path?: string;
    readonly sha256?: string;
  };
}

export interface PackReport {
  readonly ok: true;
  readonly command: "pack";
  readonly file: string;
  readonly size: number;
  readonly sha256: string;
  readonly plugin: {
    readonly id: string;
    readonly version: string;
    readonly runtime: string;
    readonly permissions: readonly string[];
  };
  readonly entries: readonly { readonly path: string; readonly size: number; readonly sha256: string }[];
  readonly artifacts: readonly BuildArtifact[];
}

export interface InspectPackageSummary {
  readonly kind: "package";
  readonly file: string;
  readonly size: number;
  readonly sha256: string;
  readonly manifest: Manifest;
  readonly files: readonly {
    readonly path: string;
    readonly size: number;
    readonly sha256: string;
  }[];
  readonly totalUnpacked: number;
  readonly permissions: readonly string[];
  readonly warnings: readonly string[];
}

export interface InspectDirectorySummary {
  readonly kind: "directory";
  readonly root: string;
  readonly manifest: Manifest;
  readonly sourceFiles: readonly string[];
  readonly distFiles: readonly string[];
  readonly warnings: readonly string[];
}

export type InspectReport = InspectPackageSummary | InspectDirectorySummary;

export interface PermissionSimulation {
  readonly declared: readonly string[];
  readonly installGranted: readonly string[];
  readonly runtimeGranted: readonly string[];
  readonly effective: readonly string[];
  readonly denied: readonly string[];
}

export interface HostBridgeRequest {
  readonly id: string;
  readonly action: "preflight" | "confirm" | "shutdown";
  readonly packagePath?: string;
  readonly preflightId?: string;
  readonly approvedPermissions?: readonly string[];
}

export interface HostBridgeErrorBody {
  readonly code: string;
  readonly message: string;
  readonly retryable?: boolean;
  readonly plugin_id?: string;
  readonly restored_version?: string;
}

export type HostBridgeResponse =
  | {
      readonly id: string;
      readonly ok: true;
      readonly result?: unknown;
    }
  | {
      readonly id: string;
      readonly ok: false;
      readonly error: HostBridgeErrorBody;
    };

export interface PreflightReportView {
  readonly preflight_id: string;
  readonly manifest: Manifest;
  readonly package: {
    readonly sha256: string;
    readonly size: number;
    readonly file_count: number;
    readonly unpacked_size: number;
  };
  readonly source: {
    readonly kind: string;
    readonly origin: string;
    readonly official: boolean;
    readonly publisher_id?: string | null;
    readonly publisher_name?: string | null;
  };
  readonly permissions: readonly {
    readonly permission: string;
    readonly base: string;
    readonly argument?: string | null;
    readonly grant: string;
    readonly mediation: string;
    readonly description: string;
  }[];
  readonly permission_diff: {
    readonly added: readonly string[];
    readonly removed: readonly string[];
    readonly unchanged: readonly string[];
    readonly previously_revoked: readonly string[];
  };
  readonly existing?: {
    readonly version: string;
    readonly state: string;
    readonly source_kind?: string;
    readonly official?: boolean;
  } | null;
  readonly required_approval: readonly string[];
  readonly warnings: readonly string[];
}

export interface InstallReceiptView {
  readonly plugin_id: string;
  readonly version: string;
  readonly previous_version?: string | null;
  readonly state: string;
  readonly install_dir: string;
  readonly data_dir: string;
  readonly source: {
    readonly kind: string;
    readonly origin: string;
    readonly official: boolean;
  };
  readonly health_checked: boolean;
  readonly committed_at_unix_ms: number;
}

export interface InstallReport {
  readonly ok: true;
  readonly command: "install";
  readonly isolatedRoot: string;
  readonly hostBridge: string;
  readonly hostBridgeKind: "explicit" | "repo-build" | "installed" | "reference";
  readonly preflight: PreflightReportView;
  readonly receipt: InstallReceiptView;
}
