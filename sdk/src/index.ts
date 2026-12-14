// @author kongweiguang

//! Runba 插件协议 v1 的 TypeScript 契约。
//!
//! 类型由 `sdk/scripts/generate.mjs` 从 JSON Schema 生成；运行时校验直接解释同一
//! 份 schema，再执行与 Rust 侧共享样例覆盖的语义规则。不要绕过 `validate*`
//! 直接把不可信 JSON 断言成生成类型。

export * from "./generated/types.ts";
export * from "./generated/catalogs.ts";
export * from "./generated/schema.ts";
export * from "./schema-validate.ts";
export * from "./rules.ts";
export * from "./issue.ts";
export * from "./validate/index.ts";
