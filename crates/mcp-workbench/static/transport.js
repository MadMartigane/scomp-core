const EXTERNAL_TOKEN_STORAGE_KEY = "scomp_workbench_external_token";

export const state = {
  target: "sandbox",
  transport: "http",
  status: null,
  activeTokenId: null,
  revokedTokenSecret: null,
  inFlightRequestId: null,
  scenarioReports: new Map(),
  scenarioRunMode: "idle",
  runningScenarioId: null,
  externalDefaultsApplied: false,
  progressCount: 0
};

export const el = {
  globalAlert: document.getElementById("global-alert"),
  ssePill: document.getElementById("sse-pill"),
  sandboxPill: document.getElementById("sandbox-pill"),
  refreshStatusBtn: document.getElementById("refresh-status-btn"),

  targetSandboxBtn: document.getElementById("target-sandbox-btn"),
  targetExternalBtn: document.getElementById("target-external-btn"),
  sandboxControls: document.getElementById("sandbox-controls"),
  externalControls: document.getElementById("external-controls"),

  sbPermission: document.getElementById("sb-permission"),
  sbTimeout: document.getElementById("sb-timeout"),
  sbLoadOnly: document.getElementById("sb-load-only"),
  sbStartBtn: document.getElementById("sb-start-btn"),
  sbRestartBtn: document.getElementById("sb-restart-btn"),
  sbStopBtn: document.getElementById("sb-stop-btn"),
  sbMcpUrl: document.getElementById("sb-mcp-url"),
  sbAdminUrl: document.getElementById("sb-admin-url"),
  sbRestarts: document.getElementById("sb-restarts"),
  sbActiveToken: document.getElementById("sb-active-token"),
  sbDbPath: document.getElementById("sb-db-path"),
  binAvailability: document.getElementById("bin-availability"),

  extMcpUrl: document.getElementById("ext-mcp-url"),
  extConfigPath: document.getElementById("ext-config-path"),
  extAdminUrl: document.getElementById("ext-admin-url"),
  extAdminPassword: document.getElementById("ext-admin-password"),

  transportHttpBtn: document.getElementById("transport-http-btn"),
  transportStdioBtn: document.getElementById("transport-stdio-btn"),
  transportAuthNote: document.getElementById("transport-auth-note"),
  bearerToken: document.getElementById("bearer-token"),
  tokUseSbBtn: document.getElementById("tok-use-sb-btn"),
  tokInvalidBtn: document.getElementById("tok-invalid-btn"),
  tokClearBtn: document.getElementById("tok-clear-btn"),
  tokCreateBtn: document.getElementById("tok-create-btn"),
  tokRevokeBtn: document.getElementById("tok-revoke-btn"),

  conversationId: document.getElementById("conversation-id"),
  newConvBtn: document.getElementById("new-conv-btn"),
  promptChips: document.getElementById("prompt-chips"),
  questionInput: document.getElementById("question-input"),
  sendAskBtn: document.getElementById("send-ask-btn"),
  listToolsBtn: document.getElementById("list-tools-btn"),
  cancelBtn: document.getElementById("cancel-btn"),
  probeAuthBtn: document.getElementById("probe-auth-btn"),

  clearProgressBtn: document.getElementById("clear-progress-btn"),
  progressLog: document.getElementById("progress-log"),

  responseMeta: document.getElementById("response-meta"),
  responseError: document.getElementById("response-error"),
  responseSummary: document.getElementById("response-summary"),
  respConvId: document.getElementById("resp-conv-id"),
  respAnswer: document.getElementById("resp-answer"),
  responseRaw: document.getElementById("response-raw"),

  scenariosSummaryPill: document.getElementById("scenarios-summary-pill"),
  runAllScenariosBtn: document.getElementById("run-all-scenarios-btn"),
  scenariosList: document.getElementById("scenarios-list"),

  inspectSource: document.getElementById("inspect-source"),
  inspectRefreshBtn: document.getElementById("inspect-refresh-btn"),
  inspectError: document.getElementById("inspect-error"),
  tabButtons: Array.from(document.querySelectorAll(".tab-btn")),
  tabPanels: {
    memory: document.getElementById("panel-memory"),
    conversations: document.getElementById("panel-conversations"),
    tokens: document.getElementById("panel-tokens")
  },
  countMemory: document.getElementById("count-memory"),
  countConversations: document.getElementById("count-conversations"),
  countTokens: document.getElementById("count-tokens"),
  tbodyMemory: document.getElementById("tbody-memory"),
  tbodyConversations: document.getElementById("tbody-conversations"),
  tbodyTokens: document.getElementById("tbody-tokens")
};

let callbacks = {
  onTargetChange: () => {},
  onInspectNeeded: async () => {}
};

export function registerTransportCallbacks({ onTargetChange, onInspectNeeded }) {
  if (onTargetChange) {
    callbacks.onTargetChange = onTargetChange;
  }
  if (onInspectNeeded) {
    callbacks.onInspectNeeded = onInspectNeeded;
  }
}

export function showGlobalError(message) {
  if (!message) {
    el.globalAlert.hidden = true;
    el.globalAlert.textContent = "";
    return;
  }
  el.globalAlert.textContent = message;
  el.globalAlert.hidden = false;
}

export function makeRequestId() {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return crypto.randomUUID();
  }
  return `req-${Date.now()}-${Math.random().toString(16).slice(2, 10)}`;
}

async function apiRequest(url, options) {
  const res = await fetch(url, options);
  const contentType = res.headers.get("content-type") || "";
  const text = await res.text();
  let data = null;
  if (text && contentType.includes("application/json")) {
    try {
      data = JSON.parse(text);
    } catch (_err) {
      data = null;
    }
  }
  if (!res.ok) {
    const errMsg = (data && (data.error || data.message)) || text || `HTTP ${res.status}`;
    throw new Error(errMsg);
  }
  return data !== null ? data : text;
}

export function apiGet(url) {
  return apiRequest(url, { method: "GET" });
}

export function apiPost(url, body) {
  return apiRequest(url, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body)
  });
}

function loadSavedExternalToken() {
  try {
    return window.localStorage.getItem(EXTERNAL_TOKEN_STORAGE_KEY) || "";
  } catch (_err) {
    return "";
  }
}

function saveExternalToken(token) {
  try {
    const trimmed = (token || "").trim();
    if (trimmed) {
      window.localStorage.setItem(EXTERNAL_TOKEN_STORAGE_KEY, trimmed);
    } else {
      window.localStorage.removeItem(EXTERNAL_TOKEN_STORAGE_KEY);
    }
  } catch (_err) {
    // Ignore storage errors in restricted environments.
  }
}

export function currentMcpUrl() {
  if (state.target === "sandbox") {
    return state.status && state.status.sandbox && state.status.sandbox.mcp_url
      ? state.status.sandbox.mcp_url
      : null;
  }
  const val = el.extMcpUrl.value.trim();
  return val || null;
}

export function currentConfigPath() {
  if (state.target === "external") {
    const val = el.extConfigPath.value.trim();
    return val || null;
  }
  return null;
}

export function currentBearerToken() {
  const val = el.bearerToken.value.trim();
  return val || null;
}

function getSandboxOptions() {
  const parsedTimeout = Number.parseInt(el.sbTimeout.value, 10);
  return {
    permission_default: el.sbPermission.value || "reject",
    turn_timeout_secs: Number.isFinite(parsedTimeout) && parsedTimeout > 0 ? parsedTimeout : 30,
    load_only: Boolean(el.sbLoadOnly.checked)
  };
}

export function setTarget(target) {
  state.target = target;
  const isSandbox = target === "sandbox";
  el.targetSandboxBtn.classList.toggle("is-active", isSandbox);
  el.targetExternalBtn.classList.toggle("is-active", !isSandbox);
  el.sandboxControls.hidden = !isSandbox;
  el.externalControls.hidden = isSandbox;
  el.tokUseSbBtn.hidden = !isSandbox;
  el.tokCreateBtn.hidden = !isSandbox;
  el.tokRevokeBtn.hidden = !isSandbox;

  const currentToken = el.bearerToken.value.trim();
  const sandboxDefault = state.status && state.status.sandbox && state.status.sandbox.default_token
    ? state.status.sandbox.default_token
    : "";
  if (isSandbox) {
    if (sandboxDefault && (!currentToken || currentToken === loadSavedExternalToken())) {
      el.bearerToken.value = sandboxDefault;
      state.activeTokenId = state.status.sandbox.default_token_id ?? null;
      el.tokRevokeBtn.disabled = state.activeTokenId === null;
    }
  } else if (!currentToken || (sandboxDefault && currentToken === sandboxDefault)) {
    const saved = loadSavedExternalToken();
    if (saved) {
      el.bearerToken.value = saved;
    }
  }

  callbacks.onTargetChange();
}

function setTransport(transport) {
  state.transport = transport;
  const isHttp = transport === "http";
  el.transportHttpBtn.classList.toggle("is-active", isHttp);
  el.transportStdioBtn.classList.toggle("is-active", !isHttp);
  if (el.transportAuthNote) {
    el.transportAuthNote.hidden = isHttp;
  }
}

function renderSandboxStatus(sandbox) {
  const running = Boolean(sandbox && sandbox.running);
  el.sandboxPill.textContent = running ? "Fake Agent: Running" : "Fake Agent: Stopped";
  el.sandboxPill.className = `pill ${running ? "pill--ok" : "pill--muted"}`;

  el.sbMcpUrl.textContent = (sandbox && sandbox.mcp_url) || "—";
  el.sbAdminUrl.textContent = (sandbox && sandbox.admin_url) || "—";
  el.sbRestarts.textContent = sandbox ? String(sandbox.restart_count ?? 0) : "0";
  el.sbDbPath.textContent = (sandbox && sandbox.database_path) || "—";

  if (sandbox && sandbox.default_token) {
    const idPart = sandbox.default_token_id !== null && sandbox.default_token_id !== undefined
      ? ` (id=${sandbox.default_token_id})`
      : "";
    el.sbActiveToken.textContent = `${sandbox.default_token.slice(0, 18)}...${idPart}`;
    if (!el.bearerToken.value && state.target === "sandbox") {
      el.bearerToken.value = sandbox.default_token;
      state.activeTokenId = sandbox.default_token_id ?? null;
    }
  } else {
    el.sbActiveToken.textContent = "—";
  }

  el.sbRestartBtn.disabled = !running;
  el.sbStopBtn.disabled = !running;
  el.tokCreateBtn.disabled = !running;
  el.tokRevokeBtn.disabled = !running || state.activeTokenId === null;
}

function renderStatus(status) {
  state.status = status;
  if (!state.externalDefaultsApplied) {
    if (status.external_mcp_url) {
      el.extMcpUrl.value = status.external_mcp_url;
    }
    if (status.config_path) {
      el.extConfigPath.value = status.config_path;
    }
    if (status.external_admin_url) {
      el.extAdminUrl.value = status.external_admin_url;
    }
    state.externalDefaultsApplied = true;
  }

  const fakeStr = status.fake_agent_available ? "fake-acp-agent: OK" : "fake-acp-agent: Missing";
  const coreStr = status.scomp_core_available ? "scomp-core: OK" : "scomp-core: Missing";
  el.binAvailability.textContent = `${fakeStr} | ${coreStr}`;

  renderSandboxStatus(status.sandbox);
  callbacks.onTargetChange();
}

export async function refreshStatus() {
  try {
    showGlobalError("");
    const status = await apiGet("/api/status");
    renderStatus(status);
  } catch (err) {
    showGlobalError(`Failed to load status: ${err.message}`);
  }
}

async function startSandbox() {
  try {
    showGlobalError("");
    const sandbox = await apiPost("/api/sandbox/start", getSandboxOptions());
    if (state.status) {
      state.status.sandbox = sandbox;
    }
    if (sandbox.default_token) {
      el.bearerToken.value = sandbox.default_token;
      state.activeTokenId = sandbox.default_token_id ?? null;
    }
    renderSandboxStatus(sandbox);
    await callbacks.onInspectNeeded();
  } catch (err) {
    showGlobalError(`Fake Agent start failed: ${err.message}`);
  }
}

async function restartSandbox() {
  try {
    showGlobalError("");
    const sandbox = await apiPost("/api/sandbox/restart", getSandboxOptions());
    if (state.status) {
      state.status.sandbox = sandbox;
    }
    renderSandboxStatus(sandbox);
    await callbacks.onInspectNeeded();
  } catch (err) {
    showGlobalError(`Fake Agent restart failed: ${err.message}`);
  }
}

async function stopSandbox() {
  try {
    showGlobalError("");
    const sandbox = await apiPost("/api/sandbox/stop", {});
    if (state.status) {
      state.status.sandbox = sandbox;
    }
    state.activeTokenId = null;
    renderSandboxStatus(sandbox);
  } catch (err) {
    showGlobalError(`Fake Agent stop failed: ${err.message}`);
  }
}

async function createToken() {
  try {
    showGlobalError("");
    const res = await apiPost("/api/sandbox/token", { name: "mcp-client-simulator" });
    el.bearerToken.value = res.secret;
    state.activeTokenId = res.token ? res.token.id : null;
    el.tokRevokeBtn.disabled = state.activeTokenId === null;
    await callbacks.onInspectNeeded();
  } catch (err) {
    showGlobalError(`Create token failed: ${err.message}`);
  }
}

async function revokeActiveToken() {
  if (state.activeTokenId === null) {
    return;
  }
  try {
    showGlobalError("");
    const currentSecret = currentBearerToken();
    await apiPost("/api/sandbox/token/revoke", { id: state.activeTokenId });
    if (currentSecret) {
      state.revokedTokenSecret = currentSecret;
    }
    state.activeTokenId = null;
    el.tokRevokeBtn.disabled = true;
    await callbacks.onInspectNeeded();
  } catch (err) {
    showGlobalError(`Revoke token failed: ${err.message}`);
  }
}

export function connectSse({ onProgress, onScenarioFinished }) {
  function handleWorkbenchEvent(payload) {
    if (!payload || !payload.type) {
      return;
    }
    if (payload.type === "progress" && payload.data) {
      onProgress(payload.data);
    } else if (payload.type === "sandbox_changed" && payload.data) {
      if (state.status) {
        state.status.sandbox = payload.data;
      }
      renderSandboxStatus(payload.data);
    } else if (payload.type === "scenario_finished" && payload.data) {
      onScenarioFinished(payload.data);
    }
  }

  const source = new EventSource("/api/events");
  let wasDisconnected = false;
  source.onopen = () => {
    el.ssePill.textContent = "SSE: Connected";
    el.ssePill.className = "pill pill--ok";
    if (wasDisconnected) {
      wasDisconnected = false;
      void refreshStatus();
    }
  };
  source.onerror = () => {
    wasDisconnected = true;
    el.ssePill.textContent = "SSE: Reconnecting";
    el.ssePill.className = "pill pill--warn";
  };
  source.onmessage = (event) => {
    try {
      const parsed = JSON.parse(event.data);
      handleWorkbenchEvent(parsed);
    } catch (_err) {
      // Ignore non-JSON keepalive frames.
    }
  };

  for (const eventName of ["progress", "sandbox_changed", "scenario_finished"]) {
    source.addEventListener(eventName, (event) => {
      try {
        const parsed = JSON.parse(event.data);
        if (parsed && parsed.type) {
          handleWorkbenchEvent(parsed);
        } else {
          handleWorkbenchEvent({ type: eventName, data: parsed });
        }
      } catch (_err) {
        // Ignore malformed event payloads.
      }
    });
  }
}

export function bindTransportEvents() {
  el.refreshStatusBtn.addEventListener("click", refreshStatus);
  el.targetSandboxBtn.addEventListener("click", () => setTarget("sandbox"));
  el.targetExternalBtn.addEventListener("click", () => setTarget("external"));

  el.sbStartBtn.addEventListener("click", startSandbox);
  el.sbRestartBtn.addEventListener("click", restartSandbox);
  el.sbStopBtn.addEventListener("click", stopSandbox);

  el.transportHttpBtn.addEventListener("click", () => setTransport("http"));
  el.transportStdioBtn.addEventListener("click", () => setTransport("stdio"));

  el.bearerToken.addEventListener("input", () => {
    if (state.target === "external") {
      saveExternalToken(el.bearerToken.value);
    }
  });
  el.tokUseSbBtn.addEventListener("click", () => {
    if (state.status && state.status.sandbox && state.status.sandbox.default_token) {
      el.bearerToken.value = state.status.sandbox.default_token;
      state.activeTokenId = state.status.sandbox.default_token_id ?? null;
      el.tokRevokeBtn.disabled = state.activeTokenId === null;
    }
  });
  el.tokInvalidBtn.addEventListener("click", () => {
    el.bearerToken.value = "invalid-dev-token";
    state.activeTokenId = null;
    el.tokRevokeBtn.disabled = true;
  });
  el.tokClearBtn.addEventListener("click", () => {
    el.bearerToken.value = "";
    state.activeTokenId = null;
    el.tokRevokeBtn.disabled = true;
    if (state.target === "external") {
      saveExternalToken("");
    }
  });
  el.tokCreateBtn.addEventListener("click", createToken);
  el.tokRevokeBtn.addEventListener("click", revokeActiveToken);
}
