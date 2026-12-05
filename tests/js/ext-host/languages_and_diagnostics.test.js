'use strict';

const { describe, test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('path');

const { EXT_HOST_JS_DIR } = require('../helpers');

const vscode = require(path.join(EXT_HOST_JS_DIR, 'vscode-api', 'index.js'));
const rpc = require(path.join(EXT_HOST_JS_DIR, 'rpc-bridge.js'));

describe('vscode.languages advanced providers and types', () => {
  test('MarkdownString, SemanticTokensBuilder, Location, SignatureHelp, InlayHint, CodeLens, and provider RPCs', async () => {
    const md = new vscode.MarkdownString('**Hello** ');
    md.appendCodeblock('let x = 1;', 'rust');
    assert.ok(md.value.includes('**Hello**') && md.value.includes('```rust'));

    const legend = new vscode.SemanticTokensLegend(['function', 'variable'], ['declaration', 'readonly']);
    const builder = new vscode.SemanticTokensBuilder(legend);
    builder.push(0, 3, 4, 'function', ['declaration']);
    builder.push(1, 4, 3, 'variable', ['readonly']);
    const semTokens = builder.build('rev-1');
    assert.strictEqual(semTokens.resultId, 'rev-1');
    assert.deepStrictEqual(semTokens.data, [0, 3, 4, 0, 1, 1, 4, 3, 1, 2]);

    const loc = new vscode.Location(vscode.Uri.file('/tmp/a.rs'), new vscode.Range(1, 2, 1, 5));
    assert.ok(loc.uri instanceof vscode.Uri);
    assert.strictEqual(loc.uri.toString(), 'file:///tmp/a.rs');
    assert.strictEqual(loc.toJSON().uri, 'file:///tmp/a.rs');
    assert.strictEqual(loc.range.start.line, 1);

    const sigHelp = new vscode.SignatureHelp();
    const sigInfo = new vscode.SignatureInformation('fn foo(a: i32)', new vscode.MarkdownString('Docs'));
    sigInfo.parameters = [new vscode.ParameterInformation('a: i32', 'Param a')];
    sigHelp.signatures.push(sigInfo);
    assert.strictEqual(sigHelp.signatures[0].parameters[0].label, 'a: i32');

    const hint = new vscode.InlayHint(new vscode.Position(0, 5), [new vscode.InlayHintLabelPart(': i32')], vscode.InlayHintKind.Type);
    assert.strictEqual(hint.kind, 1);
    assert.strictEqual(hint.label[0].value, ': i32');

    const lens = new vscode.CodeLens(new vscode.Range(0, 0, 0, 1), { title: 'Run', command: 'test.run' });
    assert.strictEqual(lens.isResolved, true);

    const d1 = vscode.languages.registerReferenceProvider('rust', { provideReferences: () => [loc] });
    const d2 = vscode.languages.registerSignatureHelpProvider('rust', { provideSignatureHelp: () => sigHelp }, '(');
    const d3 = vscode.languages.registerImplementationProvider('rust', { provideImplementation: () => [loc] });
    const d4 = vscode.languages.registerTypeDefinitionProvider('rust', { provideTypeDefinition: () => [loc] });
    const d5 = vscode.languages.registerRenameProvider('rust', {
      prepareRename: () => new vscode.Range(0, 0, 0, 3),
      provideRenameEdits: () => {
        const we = new vscode.WorkspaceEdit();
        we.replace(vscode.Uri.file('/tmp/a.rs'), new vscode.Range(0, 0, 0, 3), 'bar');
        return we;
      },
    });
    const d6 = vscode.languages.registerDocumentSemanticTokensProvider('rust', { provideDocumentSemanticTokens: () => semTokens }, legend);
    const d7 = vscode.languages.registerInlayHintsProvider('rust', { provideInlayHints: () => [hint] });
    const d8 = vscode.languages.registerCodeLensProvider('rust', { provideCodeLenses: () => [lens] });
    const d9 = vscode.languages.registerDocumentLinkProvider('rust', {
      provideDocumentLinks: () => [new vscode.DocumentLink(new vscode.Range(0, 0, 0, 5), 'https://example.com')],
    });
    const chItem = new vscode.CallHierarchyItem(12, 'foo', 'mod', vscode.Uri.file('/tmp/a.rs'), new vscode.Range(0, 0, 2, 1), new vscode.Range(0, 3, 0, 6));
    const d10 = vscode.languages.registerCallHierarchyProvider('rust', {
      prepareCallHierarchy: () => [chItem],
      provideCallHierarchyIncomingCalls: () => [new vscode.CallHierarchyIncomingCall(chItem, [new vscode.Range(1, 0, 1, 3)])],
      provideCallHierarchyOutgoingCalls: () => [new vscode.CallHierarchyOutgoingCall(chItem, [new vscode.Range(1, 0, 1, 3)])],
    });
    const thItem = new vscode.TypeHierarchyItem(11, 'MyTrait', 'mod', vscode.Uri.file('/tmp/a.rs'), new vscode.Range(0, 0, 2, 1), new vscode.Range(0, 6, 0, 13));
    const d11 = vscode.languages.registerTypeHierarchyProvider('rust', {
      prepareTypeHierarchy: () => [thItem],
      provideTypeHierarchySupertypes: () => [thItem],
      provideTypeHierarchySubtypes: () => [thItem],
    });

    try {
      const sigRes = await rpc.handleIncomingRequest('languages.provideSignatureHelp', {
        providerId: 'rust',
        uri: 'file:///tmp/a.rs',
        position: { line: 0, character: 1 },
      });
      assert.strictEqual(sigRes.signatures.length, 1);

      const semRes = await rpc.handleIncomingRequest('languages.provideDocumentSemanticTokens', {
        providerId: 'rust',
        uri: 'file:///tmp/a.rs',
      });
      assert.ok(semRes && semRes.legend && semRes.data.length === 10);

      const renameRes = await rpc.handleIncomingRequest('languages.provideRenameEdits', {
        providerId: 'rust',
        uri: 'file:///tmp/a.rs',
        position: { line: 0, character: 1 },
        newName: 'bar',
      });
      assert.strictEqual(renameRes.changes['file:///tmp/a.rs'].length, 1);

      const callRes = await rpc.handleIncomingRequest('languages.provideCallHierarchyIncomingCalls', {
        providerId: 'rust',
        item: chItem,
      });
      assert.ok(Array.isArray(callRes) && callRes.length === 1);
    } finally {
      [d1, d2, d3, d4, d5, d6, d7, d8, d9, d10, d11].forEach((d) => d.dispose());
    }
  });

  test('providers receive TextDocumentProxy, Position, and in-flight CancellationToken; DocumentLink and Hierarchy expose Uri', async () => {
    rpc.dispatchNotification('workspace.onDidOpenTextDocument', {
      uri: 'file:///proj/demo.ts',
      fileName: '/proj/demo.ts',
      languageId: 'typescript',
      version: 4,
      isDirty: true,
      isUntitled: false,
      text: 'const greeting = "hello_world";\nfunction computeValue(x: number) {\n  return x + 1;\n}',
    });

    let receivedDoc = null;
    let receivedPos = null;
    let receivedToken = null;
    let cancelFired = false;

    const hoverDisp = vscode.languages.registerHoverProvider('typescript', {
      async provideHover(doc, pos, token) {
        receivedDoc = doc;
        receivedPos = pos;
        receivedToken = token;
        token.onCancellationRequested(() => {
          cancelFired = true;
        });
        await new Promise((r) => setTimeout(r, 30));
        return new vscode.Hover(new vscode.MarkdownString(`word=${doc.getText(doc.getWordRangeAtPosition(pos))}`));
      },
    });

    try {
      const hoverPromise = rpc.handleIncomingRequest('languages.provideHover', {
        providerId: 'typescript',
        uri: 'file:///proj/demo.ts',
        position: { line: 1, character: 12 },
        cancellationId: 'cancel_req_42',
      });
      rpc.dispatchNotification('rpc.cancelRequest', { cancellationId: 'cancel_req_42' });
      const hoverRes = await hoverPromise;

      assert.ok(receivedDoc && receivedDoc.uri instanceof vscode.Uri);
      assert.strictEqual(receivedDoc.languageId, 'typescript');
      assert.strictEqual(receivedDoc.version, 4);
      assert.strictEqual(receivedDoc.lineCount, 4);
      assert.ok(receivedDoc.lineAt(1).text.includes('computeValue'));
      assert.strictEqual(receivedDoc.getText(receivedDoc.getWordRangeAtPosition(receivedPos)), 'computeValue');
      assert.ok(receivedPos instanceof vscode.Position && receivedPos.line === 1 && receivedPos.character === 12);
      assert.strictEqual(receivedToken.isCancellationRequested, true);
      assert.strictEqual(cancelFired, true);
      assert.strictEqual(hoverRes.contents[0].value, 'word=computeValue');
    } finally {
      hoverDisp.dispose();
    }

    const dl = new vscode.DocumentLink(new vscode.Range(0, 0, 0, 5), 'https://rustcode.dev/docs');
    assert.ok(dl.target instanceof vscode.Uri && dl.toJSON().target === 'https://rustcode.dev/docs');
    const chi = new vscode.CallHierarchyItem(vscode.SymbolKind.Function, 'fnA', 'mod', 'file:///proj/demo.ts', new vscode.Range(0, 0, 1, 0), new vscode.Range(0, 0, 0, 3));
    assert.ok(chi.uri instanceof vscode.Uri && chi.toJSON().uri === 'file:///proj/demo.ts');
    const thi = new vscode.TypeHierarchyItem(vscode.SymbolKind.Interface, 'IFoo', 'mod', 'file:///proj/demo.ts', new vscode.Range(0, 0, 1, 0), new vscode.Range(0, 0, 0, 4));
    assert.ok(thi.uri instanceof vscode.Uri && thi.toJSON().uri === 'file:///proj/demo.ts');
  });

  test('languages.match selectors, DiagnosticCollection full API, and extended language providers', async () => {
    const baseU = vscode.Uri.file('/workspace/project');
    const docSym = new vscode.DocumentSymbol('myFn', 'fn()', vscode.SymbolKind.Function, new vscode.Range(0, 0, 2, 1), new vscode.Range(0, 3, 0, 7));

    rpc.dispatchNotification('workspace.onDidOpenTextDocument', {
      uri: 'file:///proj/demo.ts',
      fileName: '/proj/demo.ts',
      languageId: 'typescript',
      version: 4,
      text: 'const x = 1;\n',
    });

    const tsDoc = { uri: vscode.Uri.file('/repo/src/app.ts'), fileName: '/repo/src/app.ts', languageId: 'typescript' };
    assert.strictEqual(vscode.languages.match('typescript', tsDoc), 10);
    assert.strictEqual(vscode.languages.match('*', tsDoc), 5);
    assert.strictEqual(vscode.languages.match('rust', tsDoc), 0);
    assert.strictEqual(vscode.languages.match({ scheme: 'file', pattern: '**/*.ts' }, tsDoc), 10);
    assert.strictEqual(vscode.languages.match({ pattern: new vscode.RelativePattern('/repo', 'src/*.ts') }, tsDoc), 5);
    assert.strictEqual(vscode.languages.match({ scheme: 'untitled', language: 'typescript' }, tsDoc), 0);
    assert.strictEqual(vscode.languages.match(['rust', { language: 'typescript', scheme: 'file' }], tsDoc), 10);
    assert.strictEqual(
      vscode.languages.match(
        { notebookType: 'jupyter-notebook' },
        { uri: vscode.Uri.parse('vscode-notebook-cell:///a.ipynb'), languageId: 'python', notebookType: 'jupyter-notebook' }
      ),
      10
    );
    assert.strictEqual(vscode.languages.match({ pattern: '[z-a]' }, tsDoc), 0);
    assert.strictEqual(vscode.languages.match({ pattern: new vscode.RelativePattern('/repo', '[z-a]') }, tsDoc), 0);

    const diagEvents = [];
    const diagEvDisp = vscode.languages.onDidChangeDiagnostics((e) => diagEvents.push(e.uris.map((u) => u.toString())));
    const dCol = vscode.languages.createDiagnosticCollection('eslint');
    const dUri1 = vscode.Uri.file('/repo/src/a.ts');
    const dUri2 = vscode.Uri.file('/repo/src/b.ts');
    dCol.set([
      [dUri1, [new vscode.Diagnostic(new vscode.Range(0, 0, 0, 5), 'err1', vscode.DiagnosticSeverity.Error)]],
      [dUri2, [new vscode.Diagnostic(new vscode.Range(1, 0, 1, 3), 'warn1', vscode.DiagnosticSeverity.Warning)]],
    ]);
    assert.ok(dCol.has(dUri1) && dCol.get(dUri1).length === 1);
    const iterated = [];
    dCol.forEach((u, ds) => iterated.push([u.toString(), ds.length]));
    assert.strictEqual(iterated.length, 2);
    assert.strictEqual(Array.from(dCol).length, 2);
    assert.strictEqual(vscode.languages.getDiagnostics(dUri1).length, 1);
    assert.ok(vscode.languages.getDiagnostics().length >= 2);
    assert.ok(diagEvents.length >= 1);
    dCol.delete(dUri1);
    assert.strictEqual(dCol.has(dUri1), false);
    dCol.dispose();
    diagEvDisp.dispose();

    const pDisps = [
      vscode.languages.registerDocumentSymbolProvider('typescript', { provideDocumentSymbols: (doc, tok) => (doc.uri instanceof vscode.Uri && tok ? [docSym] : []) }),
      vscode.languages.registerWorkspaceSymbolProvider({ provideWorkspaceSymbols: (q) => [new vscode.SymbolInformation(q, vscode.SymbolKind.Class, '', new vscode.Location(baseU, new vscode.Range(0, 0, 0, 1)))] }),
      vscode.languages.registerDocumentHighlightProvider('typescript', { provideDocumentHighlights: () => [new vscode.DocumentHighlight(new vscode.Range(0, 0, 0, 3))] }),
      vscode.languages.registerDocumentRangeFormattingEditProvider('typescript', { provideDocumentRangeFormattingEdits: (_d, r) => [vscode.TextEdit.replace(r, 'fmt')] }),
      vscode.languages.registerOnTypeFormattingEditProvider('typescript', { provideOnTypeFormattingEdits: (_d, p, ch) => [vscode.TextEdit.insert(p, ch)] }, ';'),
      vscode.languages.registerFoldingRangeProvider('typescript', { provideFoldingRanges: () => [new vscode.FoldingRange(0, 3)] }),
      vscode.languages.registerSelectionRangeProvider('typescript', { provideSelectionRanges: (_d, ps) => ps.map((p) => new vscode.SelectionRange(new vscode.Range(p, p))) }),
      vscode.languages.registerLinkedEditingRangeProvider('typescript', { provideLinkedEditingRanges: () => new vscode.LinkedEditingRanges([new vscode.Range(0, 0, 0, 3)]) }),
      vscode.languages.registerColorProvider('typescript', {
        provideDocumentColors: () => [new vscode.ColorInformation(new vscode.Range(0, 0, 0, 7), new vscode.Color(1, 0, 0, 1))],
        provideColorPresentations: () => [new vscode.ColorPresentation('#ff0000')],
      }),
      vscode.languages.registerEvaluatableExpressionProvider('typescript', { provideEvaluatableExpression: () => new vscode.EvaluatableExpression(new vscode.Range(0, 0, 0, 3), 'foo') }),
      vscode.languages.registerInlineValuesProvider('typescript', { provideInlineValues: () => [new vscode.InlineValueText(new vscode.Range(0, 0, 0, 3), 'x = 1')] }),
      vscode.languages.registerDocumentDropEditProvider('typescript', { provideDocumentDropEdits: () => new vscode.DocumentDropEdit('dropped') }),
      vscode.languages.registerDocumentPasteEditProvider('typescript', { provideDocumentPasteEdits: () => [new vscode.DocumentPasteEdit('pasted')] }),
      vscode.languages.registerDeclarationProvider('typescript', { provideDeclaration: () => new vscode.Location(baseU, new vscode.Range(0, 0, 0, 1)) }),
    ];

    try {
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideDocumentSymbols', { providerId: 'typescript', uri: 'file:///proj/demo.ts' })).length, 1);
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideWorkspaceSymbols', { providerId: '*', query: 'MyClass' }))[0].name, 'MyClass');
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideDocumentHighlights', { providerId: 'typescript', uri: 'file:///proj/demo.ts', position: { line: 0, character: 0 } })).length, 1);
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideDocumentRangeFormattingEdits', { providerId: 'typescript', uri: 'file:///proj/demo.ts', range: { start: { line: 0, character: 0 }, end: { line: 0, character: 3 } } })).length, 1);
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideOnTypeFormattingEdits', { providerId: 'typescript', uri: 'file:///proj/demo.ts', position: { line: 0, character: 1 }, ch: ';' }))[0].newText, ';');
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideFoldingRanges', { providerId: 'typescript', uri: 'file:///proj/demo.ts' })).length, 1);
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideSelectionRanges', { providerId: 'typescript', uri: 'file:///proj/demo.ts', positions: [{ line: 0, character: 1 }] })).length, 1);
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideLinkedEditingRanges', { providerId: 'typescript', uri: 'file:///proj/demo.ts', position: { line: 0, character: 1 } })).ranges.length, 1);
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideDocumentColors', { providerId: 'typescript', uri: 'file:///proj/demo.ts' })).length, 1);
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideColorPresentations', { providerId: 'typescript', uri: 'file:///proj/demo.ts', color: { red: 1, green: 0, blue: 0, alpha: 1 }, range: { start: { line: 0, character: 0 }, end: { line: 0, character: 7 } } }))[0].label, '#ff0000');
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideEvaluatableExpression', { providerId: 'typescript', uri: 'file:///proj/demo.ts', position: { line: 0, character: 0 } })).expression, 'foo');
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideInlineValues', { providerId: 'typescript', uri: 'file:///proj/demo.ts', viewPort: { start: { line: 0, character: 0 }, end: { line: 1, character: 0 } } }))[0].text, 'x = 1');
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideDocumentDropEdits', { providerId: 'typescript', uri: 'file:///proj/demo.ts', position: { line: 0, character: 0 }, dataTransfer: { 'text/plain': 'hi' } })).insertText, 'dropped');
      assert.strictEqual((await rpc.handleIncomingRequest('languages.provideDocumentPasteEdits', { providerId: 'typescript', uri: 'file:///proj/demo.ts', ranges: [{ start: { line: 0, character: 0 }, end: { line: 0, character: 0 } }], dataTransfer: { 'text/plain': 'hi' } }))[0].insertText, 'pasted');
      assert.ok((await rpc.handleIncomingRequest('languages.provideDeclaration', { providerId: 'typescript', uri: 'file:///proj/demo.ts', position: { line: 0, character: 0 } })).uri instanceof vscode.Uri);
    } finally {
      pDisps.forEach((d) => d.dispose());
    }

    const langList = await vscode.languages.getLanguages();
    assert.ok(langList.includes('rust') && langList.includes('typescript'));
    const langCfgDisp = vscode.languages.setLanguageConfiguration('rust', { wordPattern: /\w+/ });
    langCfgDisp.dispose();
    const langStatus = vscode.languages.createLanguageStatusItem('ra.status', 'rust');
    langStatus.text = 'rust-analyzer';
    langStatus.severity = vscode.LanguageStatusSeverity.Information;
    langStatus.dispose();
  });
});
