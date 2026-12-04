// vscode.tasks API implementation

const rpc = require('../rpc-bridge');
const { Disposable, CancellationToken, EventEmitter } = require('./types');

const TaskScope = {
  Global: 1,
  Workspace: 2,
};

const TaskRevealKind = {
  Always: 1,
  Silent: 2,
  Never: 3,
};

const TaskPanelKind = {
  Shared: 1,
  Dedicated: 2,
  New: 3,
};

class TaskGroup {
  constructor(id, label) {
    this.id = id;
    this.label = label;
    this.isDefault = undefined;
  }
}

TaskGroup.Clean = new TaskGroup('clean', 'Clean');
TaskGroup.Build = new TaskGroup('build', 'Build');
TaskGroup.Test = new TaskGroup('test', 'Test');

class ProcessExecution {
  constructor(process, argsOrOptions, options) {
    this.process = process;
    if (Array.isArray(argsOrOptions)) {
      this.args = argsOrOptions;
      this.options = options;
    } else {
      this.args = [];
      this.options = argsOrOptions;
    }
  }

  toJSON() {
    return {
      type: 'process',
      process: this.process,
      args: this.args,
      options: this.options,
    };
  }
}

class ShellExecution {
  constructor(commandLineOrCommand, argsOrOptions, options) {
    if (typeof commandLineOrCommand === 'string' && !Array.isArray(argsOrOptions)) {
      this.commandLine = commandLineOrCommand;
      this.command = undefined;
      this.args = [];
      this.options = argsOrOptions;
    } else {
      this.commandLine = undefined;
      this.command = commandLineOrCommand;
      this.args = Array.isArray(argsOrOptions) ? argsOrOptions : [];
      this.options = options;
    }
  }

  toJSON() {
    return {
      type: 'shell',
      commandLine: this.commandLine,
      command: this.command,
      args: this.args,
      options: this.options,
    };
  }
}

class CustomExecution {
  constructor(callback) {
    this.callback = callback;
  }

  toJSON() {
    return { type: 'custom' };
  }
}

class Task {
  constructor(taskDefinition, scope, name, source, execution, problemMatchers) {
    this.definition = taskDefinition;
    this.scope = scope;
    this.name = name;
    this.source = source;
    this.execution = execution;
    this.problemMatchers = Array.isArray(problemMatchers)
      ? problemMatchers
      : problemMatchers
      ? [problemMatchers]
      : [];
    this.isBackground = false;
    this.group = undefined;
    this.presentationOptions = {};
    this.runOptions = {};
    this.detail = undefined;
  }

  toJSON() {
    return {
      definition: this.definition,
      scope: this.scope,
      name: this.name,
      source: this.source,
      execution: this.execution && typeof this.execution.toJSON === 'function'
        ? this.execution.toJSON()
        : this.execution,
      problemMatchers: this.problemMatchers,
      isBackground: this.isBackground,
      group: this.group,
      presentationOptions: this.presentationOptions,
      runOptions: this.runOptions,
      detail: this.detail,
    };
  }
}

let nextTaskProviderId = 1;
let nextTaskExecutionId = 1;
const activeExecutions = [];
const _taskProviders = new Map(); // id -> { type, provider }
const _customExecutions = new Map(); // executionId -> { exec, pty }

const _onDidStartTask = new EventEmitter();
const _onDidEndTask = new EventEmitter();
const _onDidStartTaskProcess = new EventEmitter();
const _onDidEndTaskProcess = new EventEmitter();

const tasks = {
  get taskExecutions() {
    return activeExecutions.slice();
  },

  registerTaskProvider(type, provider) {
    const id = `task_provider_${nextTaskProviderId++}`;
    _taskProviders.set(id, { type, provider });
    const proxyDisp = rpc.registerObjectProxy(
      'Task',
      id,
      provider,
      ['provideTasks', 'resolveTask'],
      { selector: type, taskType: type }
    );
    rpc.fireAndForget('tasks.registerProvider', { id, type });
    return new Disposable(() => {
      _taskProviders.delete(id);
      proxyDisp.dispose();
      rpc.fireAndForget('tasks.unregisterProvider', { id, type });
    });
  },

  async fetchTasks(filter) {
    const filterObj = filter && typeof filter === 'object' ? filter : {};
    const typeFilter = typeof filterObj.type === 'string' && filterObj.type ? filterObj.type : null;
    const rpcRes = await rpc.call('tasks.fetchTasks', { filter: filterObj });

    const collected = [];
    const seen = new Set();
    const addTask = (t) => {
      if (!t || typeof t !== 'object') return;
      if (typeFilter && t.definition && t.definition.type && t.definition.type !== typeFilter) {
        return;
      }
      const key = `${t.source || ''}:${t.name || ''}:${(t.definition && t.definition.type) || ''}`;
      if (!seen.has(key)) {
        seen.add(key);
        collected.push(t);
      }
    };

    const rpcHasRealTasks = Array.isArray(rpcRes) && rpcRes.length > 0 && rpcRes.every((t) => t && t.name && t.definition);
    if (rpcHasRealTasks) {
      for (const t of rpcRes) {
        addTask(t);
      }
    }

    // Invoke registered local providers directly if host didn't already return their tasks
    for (const entry of _taskProviders.values()) {
      if (typeFilter && entry.type !== typeFilter) {
        continue;
      }
      if (entry.provider && typeof entry.provider.provideTasks === 'function') {
        try {
          const provided = await entry.provider.provideTasks(CancellationToken.None);
          if (Array.isArray(provided)) {
            for (const t of provided) {
              addTask(t);
            }
          }
        } catch (err) {
          console.error('[RustCode ExtHost] Error in TaskProvider.provideTasks:', err);
        }
      }
    }

    return collected;
  },

  async executeTask(task) {
    let resolvedTask = task;
    if (resolvedTask && !resolvedTask.execution && resolvedTask.definition && resolvedTask.definition.type) {
      for (const entry of _taskProviders.values()) {
        if (entry.type === resolvedTask.definition.type && entry.provider && typeof entry.provider.resolveTask === 'function') {
          try {
            const candidate = await entry.provider.resolveTask(resolvedTask, CancellationToken.None);
            if (candidate) {
              resolvedTask = candidate;
              break;
            }
          } catch (_) {}
        }
      }
    }

    const executionId = `task_exec_${nextTaskExecutionId++}`;
    const serializedTask = resolvedTask && typeof resolvedTask.toJSON === 'function'
      ? resolvedTask.toJSON()
      : resolvedTask;
    await rpc.call('tasks.executeTask', { id: executionId, task: serializedTask });

    let customPty = null;
    const ptyDisposables = [];

    const cleanupExecution = () => {
      const idx = activeExecutions.indexOf(exec);
      if (idx !== -1) {
        activeExecutions.splice(idx, 1);
      }
      _customExecutions.delete(executionId);
      for (const d of ptyDisposables.splice(0)) {
        if (d && typeof d.dispose === 'function') d.dispose();
      }
    };

    const exec = {
      id: executionId,
      task: resolvedTask,
      terminate() {
        cleanupExecution();
        if (customPty && typeof customPty.close === 'function') {
          try {
            customPty.close();
          } catch (_) {}
        }
        rpc.fireAndForget('tasks.terminateTask', {
          id: executionId,
          name: resolvedTask && resolvedTask.name,
          source: resolvedTask && resolvedTask.source,
        });
      },
    };
    activeExecutions.push(exec);

    if (
      resolvedTask &&
      resolvedTask.execution &&
      resolvedTask.execution instanceof CustomExecution &&
      typeof resolvedTask.execution.callback === 'function'
    ) {
      _onDidStartTask.fire({ execution: exec });
      Promise.resolve(resolvedTask.execution.callback(resolvedTask.definition))
        .then((pty) => {
          customPty = pty;
          if (!pty || typeof pty !== 'object') return;
          _customExecutions.set(executionId, { exec, pty });
          if (typeof pty.onDidWrite === 'function') {
            ptyDisposables.push(pty.onDidWrite((data) => {
              rpc.fireAndForget('tasks.writeCustomExecution', {
                id: executionId,
                data: String(data ?? ''),
              });
            }));
          }
          if (typeof pty.onDidClose === 'function') {
            ptyDisposables.push(pty.onDidClose((exitCode) => {
              const code = typeof exitCode === 'number' ? exitCode : 0;
              cleanupExecution();
              rpc.fireAndForget('tasks.closeCustomExecution', {
                id: executionId,
                exitCode: code,
              });
              _onDidEndTaskProcess.fire({ execution: exec, exitCode: code });
              _onDidEndTask.fire({ execution: exec });
            }));
          }
          if (typeof pty.open === 'function') {
            pty.open({ columns: 80, rows: 24 });
          }
        })
        .catch(() => {
          cleanupExecution();
        });
    }

    return exec;
  },

  onDidStartTask: _onDidStartTask.event,
  onDidEndTask: _onDidEndTask.event,
  onDidStartTaskProcess: _onDidStartTaskProcess.event,
  onDidEndTaskProcess: _onDidEndTaskProcess.event,
};

async function _handleCustomExecutionEvent(method, params) {
  const id = params && params.id;
  const entry = id ? _customExecutions.get(id) : null;
  if (!entry || !entry.pty) {
    return { handled: false };
  }
  if (method === 'tasks.customExecutionInput') {
    if (typeof entry.pty.handleInput === 'function') {
      await entry.pty.handleInput(String(params.data ?? ''));
    }
    return { handled: true };
  }
  if (method === 'tasks.customExecutionSetDimensions') {
    if (typeof entry.pty.setDimensions === 'function') {
      await entry.pty.setDimensions(params.dimensions);
    }
    return { handled: true };
  }
  return { handled: false };
}

rpc.createEvent('tasks.onDidStartTask')((payload) => _onDidStartTask.fire(payload));
rpc.createEvent('tasks.onDidEndTask')((payload) => {
  if (payload && payload.execution && payload.execution.id) {
    const idx = activeExecutions.findIndex((e) => e.id === payload.execution.id);
    if (idx !== -1) activeExecutions.splice(idx, 1);
  }
  _onDidEndTask.fire(payload);
});
rpc.createEvent('tasks.onDidStartTaskProcess')((payload) => _onDidStartTaskProcess.fire(payload));
rpc.createEvent('tasks.onDidEndTaskProcess')((payload) => _onDidEndTaskProcess.fire(payload));

module.exports = {
  tasks,
  TaskScope,
  TaskRevealKind,
  TaskPanelKind,
  TaskGroup,
  ProcessExecution,
  ShellExecution,
  CustomExecution,
  Task,
  _handleCustomExecutionEvent,
};
