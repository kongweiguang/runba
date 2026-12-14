// @author kongweiguang

//! 脚手架程序化导出：供测试与集成脚本复用模板生成逻辑，不产生命令行副作用。

export {
  TEMPLATES,
  displayNameFrom,
  formatScaffoldSummary,
  parseTemplate,
  scaffoldProject,
  slugify,
  validatePluginId,
  validateTextField,
} from "./scaffold.js";
export type {
  ScaffoldOptions,
  ScaffoldResult,
  TemplateInfo,
  TemplateName,
} from "./scaffold.js";
