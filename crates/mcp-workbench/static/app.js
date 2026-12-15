(() => {
  "use strict";

  const EXTERNAL_TOKEN_STORAGE_KEY = "scomp_workbench_external_token";

  const SCENARIOS = [
    { id: "tools-contract", title: "MCP tools/list contract", requiresSandbox: false },
    { id: "http-auth", title: "HTTP Bearer token, Origin, and Host validation", requiresSandbox: false },
    { id: "ask-progress", title: "ask_assistant and live notifications/progress", requiresSandbox: false },
    { id: "conversation-resume", title: "Multi-turn conversation_id resume", requiresSandbox: false },
    { id: "restart-resume", title: "Conversation resume across server restart", requiresSandbox: true },
    { id: "concurrent-busy", title: "Concurrent turn Busy error and release", requiresSandbox: true },
    { id: "timeout-cancel", title: "Turn timeout and cancellation", requiresSandbox: true },
    { id: "permissions", title: "Harness permission_default reject vs allow", requiresSandbox: true },
    { id: "memory-roundtrip", title: "Shared scomp-memory roundtrip", requiresSandbox: false },
    { id: "stdio-roundtrip", title: "Stdio transport tools/list and resume", requiresSandbox: false }
  ];

  const state = {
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

  const el = {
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

  function showGlobalError(message) {
    if (!message) {
      el.globalAlert.hidden = true;
      el.globalAlert.textContent = "";
      return;
    }
    el.globalAlert.textContent = message;
    el.globalAlert.hidden = false;
  }

  function makeRequestId() {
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

  function apiGet(url) {
    return apiRequest(url, { method: "GET" });
  }

  function apiPost(url, body) {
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

  function setTarget(target) {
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

    renderScenarios();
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
  }

  async function refreshStatus() {
    try {
      showGlobalError("");
      const status = await apiGet("/api/status");
      renderStatus(status);
    } catch (err) {
      showGlobalError(`Failed to load status: ${err.message}`);
    }
  }

  function currentMcpUrl() {
    if (state.target === "sandbox") {
      return state.status && state.status.sandbox && state.status.sandbox.mcp_url
        ? state.status.sandbox.mcp_url
        : null;
    }
    const val = el.extMcpUrl.value.trim();
    return val || null;
  }

  function currentConfigPath() {
    if (state.target === "external") {
      const val = el.extConfigPath.value.trim();
      return val || null;
    }
    return null;
  }

  function currentBearerToken() {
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

  function setResponseViewer(metaText, errorText, summaryData, rawObj) {
    el.responseMeta.textContent = metaText;
    if (errorText) {
      el.responseError.textContent = errorText;
      el.responseError.hidden = false;
    } else {
      el.responseError.textContent = "";
      el.responseError.hidden = true;
    }

    if (summaryData) {
      el.respConvId.textContent = summaryData.conversationId || "—";
      el.respAnswer.textContent = summaryData.answer ?? "";
      el.responseSummary.hidden = false;
    } else {
      el.responseSummary.hidden = true;
    }

    el.responseRaw.textContent = JSON.stringify(rawObj, null, 2);
  }

  function categoryBadgeClass(category) {
    switch (category) {
      case "Thought":
        return "pill pill--purple";
      case "ToolCall":
        return "pill pill--info";
      case "Message":
        return "pill pill--ok";
      default:
        return "pill pill--muted";
    }
  }

  function appendProgressEvent(ev) {
    if (state.progressCount === 0) {
      el.progressLog.replaceChildren();
    }
    state.progressCount += 1;

    const row = document.createElement("div");
    row.className = "progress-item";

    const timeSpan = document.createElement("span");
    timeSpan.className = "progress-time";
    const dt = ev.timestamp_ms ? new Date(ev.timestamp_ms) : new Date();
    timeSpan.textContent = dt.toLocaleTimeString();

    const badge = document.createElement("span");
    badge.className = categoryBadgeClass(ev.category);
    badge.textContent = ev.category || "Other";

    const numSpan = document.createElement("span");
    numSpan.className = "progress-num";
    const totalStr = ev.total !== null && ev.total !== undefined ? `/${ev.total}` : "";
    numSpan.textContent = `[${ev.progress ?? 0}${totalStr}]`;

    const msgSpan = document.createElement("span");
    msgSpan.className = "progress-msg";
    msgSpan.textContent = ev.message || ev.progress_token || "(no message)";

    row.append(timeSpan, badge, numSpan, msgSpan);
    el.progressLog.appendChild(row);
    el.progressLog.scrollTop = el.progressLog.scrollHeight;
  }

  function clearProgressLog() {
    state.progressCount = 0;
    const empty = document.createElement("div");
    empty.className = "empty-state";
    empty.textContent = "Waiting for notifications/progress events...";
    el.progressLog.replaceChildren(empty);
  }

  function handleWorkbenchEvent(payload) {
    if (!payload || !payload.type) {
      return;
    }
    if (payload.type === "progress" && payload.data) {
      appendProgressEvent(payload.data);
    } else if (payload.type === "sandbox_changed" && payload.data) {
      if (state.status) {
        state.status.sandbox = payload.data;
      }
      renderSandboxStatus(payload.data);
    } else if (payload.type === "scenario_finished" && payload.data) {
      state.scenarioReports.set(payload.data.id, payload.data);
      renderScenarios();
    }
  }

  function connectSse() {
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
      await refreshInspect();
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
      await refreshInspect();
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
      await refreshInspect();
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
      await refreshInspect();
    } catch (err) {
      showGlobalError(`Revoke token failed: ${err.message}`);
    }
  }

  async function sendAsk() {
    const question = el.questionInput.value.trim();
    if (!question) {
      setResponseViewer("Validation error", "Question must not be empty.", null, {});
      return;
    }

    const requestId = makeRequestId();
    state.inFlightRequestId = requestId;
    el.sendAskBtn.disabled = true;
    el.cancelBtn.disabled = false;
    setResponseViewer(`Running ask_assistant (${state.transport})...`, "", null, {});

    try {
      const payload = {
        request_id: requestId,
        transport: state.transport,
        target: state.target,
        question,
        conversation_id: el.conversationId.value.trim() || null,
        mcp_url: currentMcpUrl(),
        bearer_token: currentBearerToken(),
        config_path: currentConfigPath(),
        timeout_secs: null
      };
      const res = await apiPost("/api/mcp/ask", payload);
      if (res.conversation_id) {
        el.conversationId.value = res.conversation_id;
      }
      const meta = `${res.ok ? "OK" : "ERROR"} | ${res.duration_ms} ms | ${res.progress ? res.progress.length : 0} progress events`;
      setResponseViewer(
        meta,
        res.error || "",
        { conversationId: res.conversation_id, answer: res.answer || "" },
        res
      );
      await refreshInspect();
    } catch (err) {
      setResponseViewer("Request failed", err.message, null, { error: err.message });
    } finally {
      state.inFlightRequestId = null;
      el.sendAskBtn.disabled = false;
      el.cancelBtn.disabled = true;
    }
  }

  async function cancelInFlight() {
    if (!state.inFlightRequestId) {
      return;
    }
    try {
      await apiPost("/api/mcp/cancel", { request_id: state.inFlightRequestId });
    } catch (err) {
      showGlobalError(`Cancel failed: ${err.message}`);
    }
  }

  async function listTools() {
    try {
      setResponseViewer(`Listing tools (${state.transport})...`, "", null, {});
      const res = await apiPost("/api/mcp/tools", {
        transport: state.transport,
        target: state.target,
        mcp_url: currentMcpUrl(),
        bearer_token: currentBearerToken(),
        config_path: currentConfigPath()
      });
      const names = (res.tools || []).map((t) => `${t.name}${t.description ? `: ${t.description}` : ""}`);
      setResponseViewer(
        `Tools (${res.tools ? res.tools.length : 0})`,
        "",
        { conversationId: "tools/list", answer: names.join("\n") || "(no tools)" },
        res
      );
    } catch (err) {
      setResponseViewer("tools/list failed", err.message, null, { error: err.message });
    }
  }

  async function probeAuth() {
    const mcpUrl = currentMcpUrl();
    if (!mcpUrl) {
      setResponseViewer("Probe failed", "No MCP URL available. Start the Fake Agent or enter a Real Server MCP URL.", null, {});
      return;
    }
    try {
      setResponseViewer("Running Auth & Origin Probe...", "", null, {});
      const res = await apiPost("/api/mcp/probe-auth", {
        mcp_url: mcpUrl,
        valid_token: currentBearerToken(),
        revoked_token: state.revokedTokenSecret,
        custom_origin: null,
        custom_host: null
      });
      const lines = (res.cases || []).map(
        (c) => `${c.passed ? "PASS" : "FAIL"} | ${c.label}: expected ${c.expected_status}, got ${c.actual_status}`
      );
      setResponseViewer(
        `Auth Probe: ${res.all_passed ? "ALL PASSED" : "FAILED"}`,
        res.all_passed ? "" : "One or more auth/Origin/Host probe checks failed.",
        { conversationId: res.mcp_url, answer: lines.join("\n") },
        res
      );
    } catch (err) {
      setResponseViewer("Probe failed", err.message, null, { error: err.message });
    }
  }

  function isScenarioUnavailableForTarget(def) {
    return state.target !== "sandbox" && def.requiresSandbox;
  }

  function renderScenarios() {
    const frag = document.createDocumentFragment();
    const isRunning = state.scenarioRunMode !== "idle";
    const isRunningAll = state.scenarioRunMode === "all";
    let availableCount = 0;
    let passedCount = 0;
    let finishedCount = 0;

    el.runAllScenariosBtn.disabled = isRunning;
    el.runAllScenariosBtn.textContent = isRunningAll ? "Running..." : "Run All Scenarios";
    el.runAllScenariosBtn.classList.toggle("is-running", isRunningAll);
    el.runAllScenariosBtn.setAttribute("aria-busy", isRunningAll ? "true" : "false");

    for (const def of SCENARIOS) {
      const report = state.scenarioReports.get(def.id);
      const unavailable = isScenarioUnavailableForTarget(def);
      const isThisRunning = isRunning && state.runningScenarioId === def.id;

      if (!unavailable) {
        availableCount += 1;
        if (report) {
          finishedCount += 1;
          if (report.passed) {
            passedCount += 1;
          }
        }
      }

      const card = document.createElement("article");
      card.className = "scenario-card";
      card.classList.toggle("is-disabled", unavailable);
      card.classList.toggle("is-running", isThisRunning);
      if (unavailable) {
        card.setAttribute("aria-disabled", "true");
      }

      const head = document.createElement("div");
      head.className = "scenario-head";

      const meta = document.createElement("div");
      meta.className = "scenario-meta";

      const idLine = document.createElement("span");
      idLine.className = "scenario-id";
      idLine.textContent = def.requiresSandbox ? `${def.id} (fake agent)` : def.id;

      const titleLine = document.createElement("span");
      titleLine.className = "scenario-title";
      titleLine.textContent = def.title;

      meta.append(idLine, titleLine);

      const actions = document.createElement("div");
      actions.className = "scenario-actions";

      const pill = document.createElement("span");
      if (isThisRunning) {
        pill.className = "pill pill--info";
        pill.textContent = "Running...";
      } else if (unavailable) {
        pill.className = "pill pill--muted";
        pill.textContent = "Fake Agent only";
      } else if (!report) {
        pill.className = "pill pill--muted";
        pill.textContent = "Pending";
      } else if (report.passed) {
        pill.className = "pill pill--ok";
        pill.textContent = `PASS (${report.duration_ms}ms)`;
      } else {
        pill.className = "pill pill--err";
        pill.textContent = `FAIL (${report.duration_ms}ms)`;
      }

      const runBtn = document.createElement("button");
      runBtn.type = "button";
      runBtn.className = "btn btn--secondary btn--xs";
      runBtn.disabled = isRunning || unavailable;
      runBtn.textContent = isThisRunning ? "Running..." : "Run";
      runBtn.classList.toggle("is-running", isThisRunning);
      runBtn.setAttribute("aria-busy", isThisRunning ? "true" : "false");
      if (unavailable) {
        runBtn.title = "Requires Fake Agent mode";
      } else if (isRunning && !isThisRunning) {
        runBtn.title = "Scenario run in progress";
      }
      runBtn.addEventListener("click", () => runScenario(def.id));

      actions.append(pill, runBtn);
      head.append(meta, actions);
      card.appendChild(head);

      if (report) {
        const summary = document.createElement("div");
        summary.className = "scenario-summary";
        summary.textContent = report.summary;
        card.appendChild(summary);

        if (Array.isArray(report.steps) && report.steps.length > 0) {
          const details = document.createElement("details");
          details.className = "scenario-steps";
          const sumEl = document.createElement("summary");
          sumEl.textContent = `Steps (${report.steps.length})`;
          details.appendChild(sumEl);

          const ul = document.createElement("ul");
          ul.className = "step-list";
          for (const step of report.steps) {
            const li = document.createElement("li");
            li.className = `step-item ${step.passed ? "is-pass" : "is-fail"}`;
            const lbl = document.createElement("strong");
            lbl.textContent = `${step.passed ? "PASS" : "FAIL"}: ${step.label}`;
            const dtl = document.createElement("span");
            dtl.className = "step-detail";
            dtl.textContent = step.detail;
            li.append(lbl, dtl);
            ul.appendChild(li);
          }
          details.appendChild(ul);
          card.appendChild(details);
        }
      }

      frag.appendChild(card);
    }

    el.scenariosList.replaceChildren(frag);
    if (isRunning) {
      el.scenariosSummaryPill.className = "pill pill--info";
      el.scenariosSummaryPill.textContent = state.runningScenarioId
        ? `Running ${state.runningScenarioId}...`
        : "Running all scenarios...";
    } else if (finishedCount === 0) {
      el.scenariosSummaryPill.textContent = `${availableCount} scenarios`;
      el.scenariosSummaryPill.className = "pill pill--muted";
    } else {
      el.scenariosSummaryPill.textContent = `${passedCount}/${finishedCount} passed`;
      el.scenariosSummaryPill.className = `pill ${passedCount === finishedCount ? "pill--ok" : "pill--err"}`;
    }
  }

  async function runScenario(scenarioId) {
    if (state.scenarioRunMode !== "idle") {
      return;
    }
    if (scenarioId !== null) {
      const def = SCENARIOS.find((s) => s.id === scenarioId);
      if (def && isScenarioUnavailableForTarget(def)) {
        return;
      }
    }

    const target = state.target;
    const mcpUrl = currentMcpUrl();
    const bearerToken = currentBearerToken();
    const configPath = currentConfigPath();

    state.scenarioRunMode = scenarioId === null ? "all" : "single";
    state.runningScenarioId = scenarioId;
    showGlobalError("");
    renderScenarios();

    try {
      if (scenarioId === null && target !== "sandbox") {
        const runnable = SCENARIOS.filter((s) => !s.requiresSandbox);
        for (const def of runnable) {
          state.runningScenarioId = def.id;
          renderScenarios();
          const reports = await apiPost("/api/scenarios/run", {
            scenario: def.id,
            target,
            mcp_url: mcpUrl,
            bearer_token: bearerToken,
            config_path: configPath
          });
          for (const report of reports) {
            state.scenarioReports.set(report.id, report);
          }
        }
      } else {
        const reports = await apiPost("/api/scenarios/run", {
          scenario: scenarioId,
          target,
          mcp_url: mcpUrl,
          bearer_token: bearerToken,
          config_path: configPath
        });
        for (const report of reports) {
          state.scenarioReports.set(report.id, report);
        }
      }
      await refreshInspect();
    } catch (err) {
      showGlobalError(`Scenario run failed: ${err.message}`);
    } finally {
      state.scenarioRunMode = "idle";
      state.runningScenarioId = null;
      renderScenarios();
    }
  }

  function createCell(text) {
    const td = document.createElement("td");
    td.textContent = text;
    return td;
  }

  function renderEmptyRow(tbody, colSpan, text) {
    const tr = document.createElement("tr");
    const td = document.createElement("td");
    td.colSpan = colSpan;
    td.className = "empty-cell";
    td.textContent = text;
    tr.appendChild(td);
    tbody.replaceChildren(tr);
  }

  function renderInspect(data) {
    el.inspectSource.textContent = `Source: ${data.source}`;

    const memory = Array.isArray(data.memory) ? data.memory : [];
    const conversations = Array.isArray(data.conversations) ? data.conversations : [];
    const tokens = Array.isArray(data.tokens) ? data.tokens : [];

    el.countMemory.textContent = String(memory.length);
    el.countConversations.textContent = String(conversations.length);
    el.countTokens.textContent = String(tokens.length);

    if (memory.length === 0) {
      renderEmptyRow(el.tbodyMemory, 4, "No memory entries found.");
    } else {
      const frag = document.createDocumentFragment();
      for (const item of memory) {
        const tr = document.createElement("tr");
        tr.append(
          createCell(item.sector_id || "global"),
          createCell(item.key || ""),
          createCell(item.content || ""),
          createCell(item.updated_at || "")
        );
        frag.appendChild(tr);
      }
      el.tbodyMemory.replaceChildren(frag);
    }

    if (conversations.length === 0) {
      renderEmptyRow(el.tbodyConversations, 4, "No conversations recorded yet.");
    } else {
      const frag = document.createDocumentFragment();
      for (const conv of conversations) {
        const tr = document.createElement("tr");
        tr.className = "is-clickable";
        tr.title = "Click to populate conversation_id in simulator";
        tr.append(
          createCell(conv.conversation_id || ""),
          createCell(conv.harness || ""),
          createCell(conv.session_id || ""),
          createCell(conv.updated_at || "")
        );
        tr.addEventListener("click", () => {
          el.conversationId.value = conv.conversation_id || "";
          el.conversationId.focus();
        });
        frag.appendChild(tr);
      }
      el.tbodyConversations.replaceChildren(frag);
    }

    if (tokens.length === 0) {
      renderEmptyRow(el.tbodyTokens, 5, "No API tokens found.");
    } else {
      const frag = document.createDocumentFragment();
      for (const tok of tokens) {
        const tr = document.createElement("tr");
        const statusTd = document.createElement("td");
        const pill = document.createElement("span");
        const isRevoked = Boolean(tok.revoked_at);
        pill.className = `pill ${isRevoked ? "pill--err" : "pill--ok"}`;
        pill.textContent = isRevoked ? `Revoked (${tok.revoked_at})` : "Active";
        statusTd.appendChild(pill);

        tr.append(
          createCell(String(tok.id)),
          createCell(tok.name || ""),
          statusTd,
          createCell(tok.created_at || ""),
          createCell(tok.last_used_at || "Never")
        );
        frag.appendChild(tr);
      }
      el.tbodyTokens.replaceChildren(frag);
    }
  }

  async function refreshInspect() {
    try {
      el.inspectError.hidden = true;
      el.inspectError.textContent = "";
      const data = await apiPost("/api/inspect", {
        target: state.target,
        config_path: currentConfigPath(),
        admin_url: state.target === "external" ? (el.extAdminUrl.value.trim() || null) : null,
        admin_password: state.target === "external" ? (el.extAdminPassword.value || null) : null
      });
      renderInspect(data);
    } catch (err) {
      el.inspectError.textContent = `Inspection error: ${err.message}`;
      el.inspectError.hidden = false;
    }
  }

  function switchTab(tabName) {
    for (const btn of el.tabButtons) {
      const active = btn.dataset.tab === tabName;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-selected", active ? "true" : "false");
    }
    for (const [key, panel] of Object.entries(el.tabPanels)) {
      panel.hidden = key !== tabName;
    }
  }

  function bindEvents() {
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

    el.newConvBtn.addEventListener("click", () => {
      el.conversationId.value = "";
      el.questionInput.focus();
    });

    el.promptChips.addEventListener("click", (event) => {
      const target = event.target;
      if (target instanceof HTMLElement && target.dataset.prompt) {
        el.questionInput.value = target.dataset.prompt;
        el.questionInput.focus();
      }
    });

    el.sendAskBtn.addEventListener("click", sendAsk);
    el.cancelBtn.addEventListener("click", cancelInFlight);
    el.listToolsBtn.addEventListener("click", listTools);
    el.probeAuthBtn.addEventListener("click", probeAuth);
    el.clearProgressBtn.addEventListener("click", clearProgressLog);

    el.runAllScenariosBtn.addEventListener("click", () => runScenario(null));
    el.inspectRefreshBtn.addEventListener("click", refreshInspect);

    for (const btn of el.tabButtons) {
      btn.addEventListener("click", () => switchTab(btn.dataset.tab));
    }
  }

  async function init() {
    bindEvents();
    renderScenarios();
    connectSse();
    await refreshStatus();
    if (state.status && state.status.sandbox && !state.status.sandbox.running && state.status.config_exists) {
      setTarget("external");
    }
    if (state.status && state.status.sandbox && state.status.sandbox.running) {
      await refreshInspect();
    }
  }

  init();
})();
