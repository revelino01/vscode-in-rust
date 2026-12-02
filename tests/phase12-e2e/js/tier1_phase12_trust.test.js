'use strict';

const assert = require('assert');
const path = require('path');

const repoRoot = path.resolve(__dirname, '..', '..', '..');
const vscode = require(path.join(repoRoot, 'ext-host-js', 'vscode-api', 'index'));
const rpc = require(path.join(repoRoot, 'ext-host-js', 'rpc-bridge'));

(function runPhase12JsTrustAndWebviewTests() {
  let grantCount = 0;
  const sub = vscode.workspace.onDidGrantWorkspaceTrust(() => {
    grantCount += 1;
  });

  rpc.dispatchNotification('workspace.onDidChangeTrust', { isTrusted: false });
  assert.strictEqual(vscode.workspace.isTrusted, false);

  rpc.dispatchNotification('workspace.onDidGrantWorkspaceTrust', { isTrusted: true });
  assert.strictEqual(vscode.workspace.isTrusted, true);
  assert.strictEqual(grantCount, 1);

  // Repeat notifications in already-trusted state must not re-fire
  rpc.dispatchNotification('workspace.onDidGrantWorkspaceTrust', { isTrusted: true });
  assert.strictEqual(grantCount, 1);

  sub.dispose();

  const panel = vscode.window.createWebviewPanel('phase12.e2e', 'Phase12', 1, {
    enableScripts: true,
    localResourceRoots: [vscode.Uri.file('/workspace/media')],
  });
  const resourceUri = panel.webview.asWebviewUri(vscode.Uri.file('/workspace/media/index.js'));
  assert.strictEqual(resourceUri.scheme, 'rustcode-webview');
  assert.ok(resourceUri.path.endsWith('/media/index.js'));
  panel.dispose();

  process.stdout.write('Phase 12 JS Workspace Trust & Webview API tests passed.\n');
})();
