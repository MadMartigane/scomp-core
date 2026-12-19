import { bindInspectorEvents, refreshInspect, registerInspectorCallbacks } from "./inspector.js";
import { bindScenarioEvents, renderScenarios } from "./scenarios.js";
import { appendProgressEvent, bindSimulatorEvents, loadConversationHistory } from "./simulator.js";
import {
  bindTransportEvents,
  connectSse,
  refreshStatus,
  registerTransportCallbacks,
  setTarget,
  state
} from "./transport.js";

function handleScenarioFinished(report) {
  state.scenarioReports.set(report.id, report);
  renderScenarios();
}

async function init() {
  registerTransportCallbacks({
    onTargetChange: renderScenarios,
    onInspectNeeded: refreshInspect
  });
  registerInspectorCallbacks({
    onConversationSelected: loadConversationHistory
  });
  bindTransportEvents();
  bindSimulatorEvents();
  bindScenarioEvents();
  bindInspectorEvents();
  renderScenarios();
  connectSse({
    onProgress: appendProgressEvent,
    onScenarioFinished: handleScenarioFinished
  });
  await refreshStatus();
  if (state.status && state.status.sandbox && !state.status.sandbox.running && state.status.config_exists) {
    setTarget("external");
  }
  if (state.status && state.status.sandbox && state.status.sandbox.running) {
    await refreshInspect();
  }
}

init();
