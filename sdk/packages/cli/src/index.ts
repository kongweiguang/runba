// @author kongweiguang

//! 程序化导出：供本地脚本、测试与宿主集成复用 CLI 的构建、打包、检查、安装与开发 API。
//! 命令行入口仍在 dist/cli.js；这里不产生副作用。

export { runCli } from "./cli.js";
export { buildProject, checkProject, verifyBuiltArtifacts } from "./build.js";
export type { BuildOptions } from "./build.js";
export { runDev } from "./dev.js";
export type { DevEvent, DevOptions } from "./dev.js";
export { CliError, isCliError, toCliError } from "./errors.js";
export { installPackage } from "./install.js";
export type { InstallOptions } from "./install.js";
export { inspectDirectory, inspectPackage, isRunbaFile, packProject, validatePackageArchive } from "./package.js";
export type { PackOptions } from "./package.js";
export { readProject, scriptBuildPlan } from "./project.js";
export { runProjectTests } from "./test-runner.js";
export type { ProjectTestRun, TestOptions } from "./test-runner.js";
export { HostBridgeSession, resolveHostBridge, validateIsolatedRoot } from "./host-bridge.js";
export { readZip, writeZip } from "./zip.js";
export type { ZipArchive, ZipInputEntry, ZipReadEntry } from "./zip.js";
export type * from "./types.js";
