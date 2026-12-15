import { apiPost, currentConfigPath, el, state } from "./transport.js";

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

export function bindInspectorEvents() {
  el.inspectRefreshBtn.addEventListener("click", refreshInspect);
  for (const btn of el.tabButtons) {
    btn.addEventListener("click", () => switchTab(btn.dataset.tab));
  }
}
