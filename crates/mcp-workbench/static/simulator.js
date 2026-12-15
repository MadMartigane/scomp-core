import { refreshInspect } from "./inspector.js";
import {
  apiPost,
  currentBearerToken,
  currentConfigPath,
  currentMcpUrl,
  el,
  makeRequestId,
  showGlobalError,
  state
} from "./transport.js";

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

export function appendProgressEvent(ev) {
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

export function bindSimulatorEvents() {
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
}
