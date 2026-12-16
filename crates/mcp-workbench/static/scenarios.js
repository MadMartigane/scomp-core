import { refreshInspect } from "./inspector.js";
import {
  apiPost,
  currentBearerToken,
  currentConfigPath,
  currentMcpUrl,
  el,
  showGlobalError,
  state
} from "./transport.js";

function getScenarioDescriptors() {
  return state.status && Array.isArray(state.status.scenarios)
    ? state.status.scenarios
    : [];
}

function isScenarioUnavailableForTarget(def) {
  return state.target !== "sandbox" && Boolean(def.requires_sandbox);
}

export function renderScenarios() {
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

  for (const def of getScenarioDescriptors()) {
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
    idLine.textContent = def.requires_sandbox ? `${def.id} (fake agent)` : def.id;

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
    const def = getScenarioDescriptors().find((s) => s.id === scenarioId);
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
    await refreshInspect();
  } catch (err) {
    showGlobalError(`Scenario run failed: ${err.message}`);
  } finally {
    state.scenarioRunMode = "idle";
    state.runningScenarioId = null;
    renderScenarios();
  }
}

export function bindScenarioEvents() {
  el.runAllScenariosBtn.addEventListener("click", () => runScenario(null));
}
