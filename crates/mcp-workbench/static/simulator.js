import { highlightActiveConversation, refreshInspect } from "./inspector.js";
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

const EMPTY_THREAD_TEXT =
  "Start a new conversation or select one from the list to load its history via ACP session/load.";

let threadEpoch = 0;

function setResponseMeta(metaText, errorText, rawObj, openRaw = false) {
  el.responseMeta.textContent = metaText;
  if (errorText) {
    el.responseError.textContent = errorText;
    el.responseError.hidden = false;
  } else {
    el.responseError.textContent = "";
    el.responseError.hidden = true;
  }
  el.responseRaw.textContent = JSON.stringify(rawObj, null, 2);
  if (openRaw && el.responseRawDetails) {
    el.responseRawDetails.open = true;
  }
}

function updateLoadHistoryButton() {
  el.loadHistoryBtn.disabled = el.conversationId.value.trim().length === 0;
}

export function renderThread() {
  if (!Array.isArray(state.messages) || state.messages.length === 0) {
    const empty = document.createElement("div");
    empty.className = "empty-state";
    empty.textContent = EMPTY_THREAD_TEXT;
    el.chatThread.replaceChildren(empty);
    return;
  }

  const frag = document.createDocumentFragment();
  for (const item of state.messages) {
    if (!item || typeof item !== "object") {
      continue;
    }

    if (item.kind === "message" && (item.role === "user" || item.role === "assistant")) {
      const bubble = document.createElement("div");
      bubble.className = `chat-msg ${item.role === "user" ? "chat-msg--user" : "chat-msg--assistant"}`;

      const label = document.createElement("span");
      label.className = "chat-msg-label";
      label.textContent = item.role === "user" ? "You" : "Assistant";

      const text = document.createElement("div");
      text.className = "chat-msg-text";
      text.textContent = item.text || "";

      bubble.append(label, text);
      frag.appendChild(bubble);
    } else if (item.kind === "message" && item.role === "thought") {
      const details = document.createElement("details");
      details.className = "chat-detail chat-detail--thought";

      const summary = document.createElement("summary");
      summary.textContent = "Thought";

      const body = document.createElement("div");
      body.className = "chat-detail-body";
      body.textContent = item.text || "";

      details.append(summary, body);
      frag.appendChild(details);
    } else if (item.kind === "tool_call") {
      const details = document.createElement("details");
      details.className = "chat-detail chat-detail--tool";

      const title = item.title || item.id || "tool";
      const statusSuffix = item.status ? ` (${item.status})` : "";
      const summary = document.createElement("summary");
      summary.textContent = `Tool: ${title}${statusSuffix}`;

      const body = document.createElement("div");
      body.className = "chat-detail-body";
      body.textContent = item.id ? `id: ${item.id}` : "Tool call";

      details.append(summary, body);
      frag.appendChild(details);
    }
  }

  if (!frag.hasChildNodes()) {
    const empty = document.createElement("div");
    empty.className = "empty-state";
    empty.textContent = EMPTY_THREAD_TEXT;
    el.chatThread.replaceChildren(empty);
    return;
  }

  el.chatThread.replaceChildren(frag);
  el.chatThread.scrollTop = el.chatThread.scrollHeight;
}

export async function loadConversationHistory(conversationId) {
  const convId = (conversationId || "").trim();
  if (!convId) {
    return;
  }

  const epoch = ++threadEpoch;

  state.messages = [];
  state.activeConversationId = convId;
  el.conversationId.value = convId;
  updateLoadHistoryButton();
  highlightActiveConversation(convId);
  renderThread();
  setResponseMeta(`Loading history for ${convId}...`, "", {});

  try {
    const res = await apiPost("/api/conversations/history", {
      target: state.target,
      conversation_id: convId,
      mcp_url: currentMcpUrl(),
      bearer_token: currentBearerToken(),
      config_path: currentConfigPath()
    });
    if (epoch !== threadEpoch) {
      return;
    }
    const items = Array.isArray(res.items) ? res.items : [];
    state.messages = items;
    if (res.conversation_id) {
      state.activeConversationId = res.conversation_id;
      el.conversationId.value = res.conversation_id;
      updateLoadHistoryButton();
      highlightActiveConversation(res.conversation_id);
    }
    renderThread();
    setResponseMeta(`Loaded ${items.length} items via session/load`, "", res);
  } catch (err) {
    if (epoch !== threadEpoch) {
      return;
    }
    state.messages = [];
    renderThread();
    setResponseMeta("History load failed", err.message, { error: err.message });
  }
}

function startNewConversation() {
  threadEpoch += 1;
  el.conversationId.value = "";
  state.activeConversationId = null;
  state.messages = [];
  updateLoadHistoryButton();
  highlightActiveConversation(null);
  renderThread();
  setResponseMeta("New conversation ready", "", {});
  el.questionInput.focus();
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
    setResponseMeta("Validation error", "Question must not be empty.", {});
    return;
  }

  const epoch = threadEpoch;
  const requestId = makeRequestId();
  state.inFlightRequestId = requestId;
  el.sendAskBtn.disabled = true;
  el.cancelBtn.disabled = false;

  const userMessage = { kind: "message", role: "user", text: question };
  const userMessageIndex = state.messages.length;
  let userMessagePending = true;
  state.messages.push(userMessage);
  renderThread();
  setResponseMeta(`Running ask_assistant (${state.transport})...`, "", {});

  const rollbackUserMessage = () => {
    if (!userMessagePending) {
      return;
    }
    userMessagePending = false;
    if (epoch === threadEpoch && state.messages[userMessageIndex] === userMessage) {
      state.messages.splice(userMessageIndex, 1);
      renderThread();
    }
  };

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
    if (epoch === threadEpoch) {
      if (res.conversation_id) {
        el.conversationId.value = res.conversation_id;
        state.activeConversationId = res.conversation_id;
        updateLoadHistoryButton();
      }
      if (res.ok) {
        userMessagePending = false;
        state.messages.push({ kind: "message", role: "assistant", text: res.answer || "" });
        el.questionInput.value = "";
        renderThread();
      }
      const meta = `${res.ok ? "OK" : "ERROR"} | ${res.duration_ms} ms | ${res.progress ? res.progress.length : 0} progress events`;
      setResponseMeta(meta, res.error || "", res);
    }
    await refreshInspect();
    if (epoch === threadEpoch && res.conversation_id) {
      highlightActiveConversation(res.conversation_id);
    }
  } catch (err) {
    if (epoch === threadEpoch) {
      setResponseMeta("Request failed", err.message, { error: err.message });
    }
  } finally {
    rollbackUserMessage();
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
    setResponseMeta(`Listing tools (${state.transport})...`, "", {});
    const res = await apiPost("/api/mcp/tools", {
      transport: state.transport,
      target: state.target,
      mcp_url: currentMcpUrl(),
      bearer_token: currentBearerToken(),
      config_path: currentConfigPath()
    });
    const count = Array.isArray(res.tools) ? res.tools.length : 0;
    setResponseMeta(`Tools (${count}) — see Raw JSON`, "", res, true);
  } catch (err) {
    setResponseMeta("tools/list failed", err.message, { error: err.message }, true);
  }
}

async function probeAuth() {
  const mcpUrl = currentMcpUrl();
  if (!mcpUrl) {
    setResponseMeta(
      "Probe failed",
      "No MCP URL available. Start the Fake Agent or enter a Real Server MCP URL.",
      {}
    );
    return;
  }
  try {
    setResponseMeta("Running Auth & Origin Probe...", "", {});
    const res = await apiPost("/api/mcp/probe-auth", {
      mcp_url: mcpUrl,
      valid_token: currentBearerToken(),
      revoked_token: state.revokedTokenSecret,
      custom_origin: null,
      custom_host: null
    });
    setResponseMeta(
      `Auth Probe: ${res.all_passed ? "ALL PASSED" : "FAILED"} — see Raw JSON`,
      res.all_passed ? "" : "One or more auth/Origin/Host probe checks failed.",
      res,
      true
    );
  } catch (err) {
    setResponseMeta("Probe failed", err.message, { error: err.message }, true);
  }
}

export function bindSimulatorEvents() {
  el.newConvBtn.addEventListener("click", startNewConversation);
  el.conversationId.addEventListener("input", updateLoadHistoryButton);
  el.loadHistoryBtn.addEventListener("click", () => {
    void loadConversationHistory(el.conversationId.value);
  });

  el.questionInput.addEventListener("keydown", (event) => {
    if ((event.ctrlKey || event.metaKey) && event.key === "Enter" && !el.sendAskBtn.disabled) {
      event.preventDefault();
      void sendAsk();
    }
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

  updateLoadHistoryButton();
  renderThread();
}
