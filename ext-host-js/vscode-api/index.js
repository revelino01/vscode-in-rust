// Main entry point for `require('vscode')` shim

const types = require('./types');
const commands = require('./commands');
const window = require('./window');
const workspace = require('./workspace');
const languages = require('./languages');
const { env, extensions } = require('./env');
const { l10n } = require('./l10n');
const {
  comments,
  CommentThreadCollapsibleState,
  CommentMode,
  CommentThreadState,
  CommentReply,
} = require('./comments');
const {
  notebooks,
  NotebookCellKind,
  NotebookCellStatusBarAlignment,
  NotebookCellStatusBarItem,
  NotebookCellData,
  NotebookData,
  NotebookCellOutput,
  NotebookCellOutputItem,
  NotebookRange,
  NotebookEdit,
  NotebookController,
  NotebookCellExecution,
} = require('./notebooks');
const {
  scm,
  SourceControlInputBoxValidationType,
  SourceControlInputBox,
  SourceControlResourceGroup,
  SourceControl,
} = require('./scm');
const {
  debug,
  DebugConsoleMode,
  DebugConfigurationProviderTriggerKind,
  DataBreakpointAccessType,
  Breakpoint,
  SourceBreakpoint,
  FunctionBreakpoint,
  DataBreakpoint,
  DebugThread,
  DebugStackFrame,
  DebugAdapterExecutable,
  DebugAdapterServer,
  DebugAdapterNamedPipeServer,
  DebugAdapterInlineImplementation,
} = require('./debug');
const {
  tasks,
  TaskScope,
  TaskRevealKind,
  TaskPanelKind,
  TaskGroup,
  ProcessExecution,
  ShellExecution,
  CustomExecution,
  Task,
} = require('./tasks');
const {
  tests,
  TestRunProfileKind,
  TestMessage,
  TestTag,
  TestRunRequest,
  TestItem,
  TestItemCollection,
  TestRun,
  TestRunProfile,
  TestController,
  TestCoverageCount,
  FileCoverage,
  StatementCoverage,
  BranchCoverage,
  DeclarationCoverage,
} = require('./tests');
const { authentication } = require('./authentication');

const vscode = {
  // Types
  ...types,
  CommentThreadCollapsibleState,
  CommentMode,
  CommentThreadState,
  CommentReply,
  NotebookCellKind,
  NotebookCellStatusBarAlignment,
  NotebookCellStatusBarItem,
  NotebookCellData,
  NotebookData,
  NotebookCellOutput,
  NotebookCellOutputItem,
  NotebookRange,
  NotebookEdit,
  NotebookController,
  NotebookCellExecution,
  SourceControlInputBoxValidationType,
  SourceControlInputBox,
  SourceControlResourceGroup,
  SourceControl,
  DebugConsoleMode,
  DebugConfigurationProviderTriggerKind,
  DataBreakpointAccessType,
  Breakpoint,
  SourceBreakpoint,
  FunctionBreakpoint,
  DataBreakpoint,
  DebugThread,
  DebugStackFrame,
  DebugAdapterExecutable,
  DebugAdapterServer,
  DebugAdapterNamedPipeServer,
  DebugAdapterInlineImplementation,
  TaskScope,
  TaskRevealKind,
  TaskPanelKind,
  TaskGroup,
  ProcessExecution,
  ShellExecution,
  CustomExecution,
  Task,
  TestRunProfileKind,
  TestMessage,
  TestTag,
  TestRunRequest,
  TestItem,
  TestItemCollection,
  TestRun,
  TestRunProfile,
  TestController,
  TestCoverageCount,
  FileCoverage,
  StatementCoverage,
  BranchCoverage,
  DeclarationCoverage,

  // Namespaces
  commands,
  window,
  workspace,
  languages,
  comments,
  notebooks,
  scm,
  debug,
  tasks,
  tests,
  authentication,
  env,
  extensions,
  l10n,
  version: '1.100.0',
};

if (typeof globalThis !== 'undefined') {
  globalThis[Symbol.for('rustcode.vscodeApi')] = vscode;
}

module.exports = vscode;
