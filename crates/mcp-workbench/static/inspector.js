import { apiPost, currentConfigPath, el, state } from "./transport.js";

let callbacks = {
  onConversationSelected: async () => {}
};

export function registerInspectorCallbacks({ onConversationSelected }) {
  if (onConversationSelected) {
    callbacks.onConversationSelected = onConversationSelected;
  }
}

export function highlightActiveConversation(conversationId) {
  const items = el.convList.querySelectorAll(".conv-item");
  for (const item of items) {
    const isActive = Boolean(conversationId) && item.dataset.conversationId === conversationId;
    item.classList.toggle("is-active", isActive);
    if (isActive) {
      item.setAttribute("aria-current", "true");
    } else {
      item.removeAttribute("aria-current");
    }
  }
}

function renderEmptyConversations(text) {
  const empty = document.createElement("div");
  empty.className = "empty-state";
  empty.textContent = text;
  el.convList.replaceChildren(empty);
}

function renderConversations(data) {
  el.inspectSource.textContent = `Source: ${data.source}`;
  const conversations = Array.isArray(data.conversations) ? data.conversations : [];
  el.countConversations.textContent = String(conversations.length);

  if (conversations.length === 0) {
    renderEmptyConversations("No conversations recorded yet.");
    return;
  }

  const frag = document.createDocumentFragment();
  for (const conv of conversations) {
    const convId = conv.conversation_id || "";
    const btn = document.createElement("button");
    btn.type = "button";
    btn.className = "conv-item";
    btn.dataset.conversationId = convId;
    btn.title = convId;

    const top = document.createElement("div");
    top.className = "conv-item-top";

    const idSpan = document.createElement("span");
    idSpan.className = "conv-item-id";
    idSpan.textContent = convId;

    const harnessPill = document.createElement("span");
    harnessPill.className = "pill pill--muted";
    harnessPill.textContent = conv.harness || "unknown";

    top.append(idSpan, harnessPill);

    const meta = document.createElement("span");
    meta.className = "conv-item-meta";
    meta.textContent = conv.updated_at || "";

    btn.append(top, meta);
    btn.addEventListener("click", () => {
      if (convId) {
        void callbacks.onConversationSelected(convId);
      }
    });

    frag.appendChild(btn);
  }

  el.convList.replaceChildren(frag);
  highlightActiveConversation(state.activeConversationId);
}

export async function refreshInspect() {
  try {
    el.inspectError.hidden = true;
    el.inspectError.textContent = "";
    const data = await apiPost("/api/inspect", {
      target: state.target,
      config_path: currentConfigPath(),
      admin_url: state.target === "external" ? (el.extAdminUrl.value.trim() || null) : null,
      admin_password: state.target === "external" ? (el.extAdminPassword.value || null) : null
    });
    renderConversations(data);
  } catch (err) {
    el.inspectError.textContent = `Inspection error: ${err.message}`;
    el.inspectError.hidden = false;
  }
}

export function bindInspectorEvents() {
  el.inspectRefreshBtn.addEventListener("click", refreshInspect);
}
