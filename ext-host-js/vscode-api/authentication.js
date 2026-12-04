// vscode.authentication API implementation

const rpc = require('../rpc-bridge');
const { Disposable, EventEmitter } = require('./types');

const _providers = new Map();
const _sessionPreferences = new Map();
const _onDidChangeSessions = new EventEmitter();

function sessionCoversScopes(session, requiredScopes) {
  if (!session || typeof session !== 'object') return false;
  if (!Array.isArray(requiredScopes) || requiredScopes.length === 0) return true;
  const sessionScopes = Array.isArray(session.scopes) ? session.scopes : [];
  return requiredScopes.every((s) => sessionScopes.includes(s));
}

function sessionMatchesAccount(session, account) {
  if (!account) return true;
  if (!session || !session.account) return false;
  if (account.id && session.account.id) {
    return session.account.id === account.id;
  }
  if (account.label && session.account.label) {
    return session.account.label === account.label;
  }
  return true;
}

const authentication = {
  async getSession(providerId, scopes, options = {}) {
    const scopeList = Array.isArray(scopes) ? scopes.slice() : [];
    const opts = options && typeof options === 'object' ? options : {};
    const normalizedOptions = {
      createIfNone: Boolean(opts.createIfNone),
      forceNewSession: opts.forceNewSession === true
        ? true
        : (opts.forceNewSession && typeof opts.forceNewSession === 'object' ? opts.forceNewSession : false),
      silent: Boolean(opts.silent),
      clearSessionPreference: Boolean(opts.clearSessionPreference),
      ...(opts.account ? { account: opts.account } : {}),
    };

    if (normalizedOptions.clearSessionPreference) {
      _sessionPreferences.delete(providerId);
    }

    const rpcRes = await rpc.call('authentication.getSession', {
      providerId,
      scopes: scopeList,
      options: normalizedOptions,
    });

    if (rpcRes && typeof rpcRes === 'object' && !rpcRes.delegateToLocal && (rpcRes.id || rpcRes.accessToken)) {
      if (rpcRes.id) {
        _sessionPreferences.set(providerId, rpcRes.id);
      }
      return rpcRes;
    }

    // Local provider resolution flow (when running locally or host delegates to provider)
    const entry = _providers.get(providerId);
    if (!entry || !entry.provider) {
      return undefined;
    }
    const provider = entry.provider;
    const providerOpts = normalizedOptions.account ? { account: normalizedOptions.account } : {};

    if (normalizedOptions.forceNewSession) {
      if (typeof provider.createSession === 'function') {
        const created = await provider.createSession(scopeList, providerOpts);
        if (created && created.id) {
          _sessionPreferences.set(providerId, created.id);
        }
        return created || undefined;
      }
      return undefined;
    }

    let sessions = [];
    if (typeof provider.getSessions === 'function') {
      const res = await provider.getSessions(scopeList, providerOpts);
      if (Array.isArray(res)) {
        sessions = res;
      }
    }

    const matching = sessions.filter(
      (s) => sessionCoversScopes(s, scopeList) && sessionMatchesAccount(s, normalizedOptions.account)
    );
    if (matching.length > 0) {
      const preferredId = _sessionPreferences.get(providerId);
      const picked = (preferredId && matching.find((s) => s.id === preferredId)) || matching[0];
      if (picked && picked.id) {
        _sessionPreferences.set(providerId, picked.id);
      }
      return picked;
    }

    if (normalizedOptions.createIfNone && !normalizedOptions.silent) {
      if (typeof provider.createSession === 'function') {
        const created = await provider.createSession(scopeList, providerOpts);
        if (created && created.id) {
          _sessionPreferences.set(providerId, created.id);
        }
        return created || undefined;
      }
    }

    return undefined;
  },

  async getAccounts(providerId) {
    const res = await rpc.call('authentication.getAccounts', { providerId });
    if (Array.isArray(res) && res.length > 0) {
      return res;
    }
    const entry = _providers.get(providerId);
    if (entry && entry.provider && typeof entry.provider.getSessions === 'function') {
      const sessions = await entry.provider.getSessions([], {});
      if (Array.isArray(sessions)) {
        const seen = new Map();
        for (const s of sessions) {
          if (s && s.account && s.account.id && !seen.has(s.account.id)) {
            seen.set(s.account.id, s.account);
          }
        }
        return Array.from(seen.values());
      }
    }
    return Array.isArray(res) ? res : [];
  },

  registerAuthenticationProvider(id, label, provider, options = {}) {
    const supportsMultipleAccounts = Boolean(options && options.supportsMultipleAccounts);
    _providers.set(id, { id, label, provider, supportsMultipleAccounts });
    const proxyDisp = rpc.registerObjectProxy(
      'Authentication',
      id,
      provider,
      ['getSessions', 'createSession', 'removeSession'],
      { selector: id, id, label, supportsMultipleAccounts }
    );

    let sessionsSub = null;
    if (provider && typeof provider.onDidChangeSessions === 'function') {
      sessionsSub = provider.onDidChangeSessions((ev) => {
        rpc.fireAndForget('authentication.didChangeSessions', {
          providerId: id,
          added: (ev && ev.added) || [],
          removed: (ev && ev.removed) || [],
          changed: (ev && ev.changed) || [],
        });
        _onDidChangeSessions.fire({
          provider: { id, label },
        });
      });
    }

    rpc.fireAndForget('authentication.registerProvider', {
      id,
      label,
      supportsMultipleAccounts,
    });

    return new Disposable(() => {
      if (sessionsSub && typeof sessionsSub.dispose === 'function') {
        sessionsSub.dispose();
      }
      _providers.delete(id);
      _sessionPreferences.delete(id);
      proxyDisp.dispose();
      rpc.fireAndForget('authentication.unregisterProvider', { id });
    });
  },

  onDidChangeSessions: _onDidChangeSessions.event,
};

rpc.createEvent('authentication.onDidChangeSessions')((payload) => {
  if (!payload || typeof payload !== 'object') return;
  if (payload.provider && payload.provider.id) {
    _onDidChangeSessions.fire({ provider: payload.provider });
  } else if (payload.providerId) {
    const entry = _providers.get(payload.providerId);
    _onDidChangeSessions.fire({
      provider: { id: payload.providerId, label: (entry && entry.label) || payload.providerId },
    });
  }
});

module.exports = {
  authentication,
};
