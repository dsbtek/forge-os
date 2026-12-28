const overlayState = {
  snapshot: null,
  lastTranscript: null,
  activeApprovalTaskId: null,
  activeCancelTaskId: null,
};

async function ipc(kind, payload = {}) {
  const res = await fetch('/api/ipc', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ kind, payload }),
  });
  const data = await res.json();
  if (!data.ok) throw new Error(data.error || 'IPC request failed');
  return data.data;
}

function stateGlyph(s) {
  switch (s) {
    case 'listening': return 'MIC';
    case 'transcribing': return '...';
    case 'planning': return 'PLN';
    case 'verifying': return 'CHK';
    case 'executing': return 'RUN';
    case 'awaiting_approval': return '!';
    case 'speaking': return 'SPK';
    case 'complete': return 'OK';
    case 'error': return 'ERR';
    case 'cancelled': return 'X';
    default: return 'F';
  }
}

function setFeedback(text) {
  document.getElementById('overlay-feedback').textContent = text;
}

function showInputForm(prefill) {
  const form = document.getElementById('overlay-form');
  const input = document.getElementById('overlay-input');
  const typeBtn = document.getElementById('type-btn');
  form.hidden = false;
  typeBtn.setAttribute('aria-expanded', 'true');
  if (typeof prefill === 'string' && prefill.trim()) {
    input.value = prefill;
  }
  input.focus();
}

function hideInputForm() {
  document.getElementById('overlay-form').hidden = true;
  document.getElementById('type-btn').setAttribute('aria-expanded', 'false');
}

function deriveEffectiveState(snap) {
  const voiceOverlay = snap.voice?.overlay || {
    state: 'idle',
    label: 'Idle',
    mic_active: false,
    muted: false,
    transcript: null,
  };
  const tasks = snap.tasks || [];
  const activeTask = [...tasks]
    .reverse()
    .find((t) => !['verified', 'partial', 'failed', 'cancelled'].includes(t.state));
  const pendingApprovalTask = [...tasks].reverse().find((t) => Boolean(t.pending_approval));

  if (pendingApprovalTask) {
    return {
      state: 'awaiting_approval',
      label: 'Awaiting approval',
      detail: `${pendingApprovalTask.task_id}: ${pendingApprovalTask.pending_approval.summary}`,
      micActive: voiceOverlay.mic_active,
      muted: voiceOverlay.muted,
      approvalTask: pendingApprovalTask,
      activeTask: pendingApprovalTask,
      transcript: voiceOverlay.transcript,
    };
  }

  if (voiceOverlay.state !== 'idle') {
    return {
      state: voiceOverlay.state,
      label: voiceOverlay.label,
      detail: voiceOverlay.assistant_reply
        ? voiceOverlay.assistant_reply
        : voiceOverlay.transcript
          ? `Transcript: "${voiceOverlay.transcript}"`
          : voiceOverlay.mic_active
            ? 'Microphone active — click Stop or press Escape to end capture.'
            : `Voice session: ${voiceOverlay.label}`,
      micActive: voiceOverlay.mic_active,
      muted: voiceOverlay.muted,
      approvalTask: null,
      activeTask,
      transcript: voiceOverlay.transcript,
    };
  }

  if (activeTask) {
    const taskState = activeTask.state === 'selecting_skills' ? 'planning' : activeTask.state;
    const labels = {
      planning: 'Thinking',
      executing: 'Executing',
      verifying: 'Verifying',
    };
    return {
      state: taskState,
      label: labels[taskState] || taskState,
      detail: `Task ${activeTask.task_id} (${activeTask.state})`,
      micActive: false,
      muted: voiceOverlay.muted,
      approvalTask: null,
      activeTask,
      transcript: voiceOverlay.transcript,
    };
  }

  const lastTask = tasks.length ? tasks[tasks.length - 1] : null;
  const wakePhrase = snap.voice?.config?.wake_phrase || 'Hey Forge';
  return {
    state: 'idle',
    label: 'Idle',
    detail: lastTask
      ? `Last: ${lastTask.task_id} (${lastTask.state})`
      : `Say "${wakePhrase}", press Speak, or type a task.`,
    micActive: false,
    muted: Boolean(voiceOverlay.muted || snap.voice?.config?.muted),
    approvalTask: null,
    activeTask: null,
    transcript: voiceOverlay.transcript,
  };
}

function renderOverlay() {
  const snap = overlayState.snapshot;
  if (!snap) return;

  const eff = deriveEffectiveState(snap);
  const shell = document.getElementById('overlay-shell');
  shell.dataset.state = eff.state;
  document.getElementById('orb-core').textContent = stateGlyph(eff.state);
  document.getElementById('state-chip').textContent = eff.label;
  document.getElementById('status-detail').textContent = eff.detail;

  const micEl = document.getElementById('mic-indicator');
  micEl.textContent = eff.muted ? 'Mic muted' : eff.micActive ? 'Mic active' : 'Mic off';

  const speakBtn = document.getElementById('speak-btn');
  const isListening = eff.state === 'listening' || eff.state === 'wake_detected';
  const isTranscribing = eff.state === 'transcribing';
  speakBtn.textContent = isListening ? 'Stop Mic' : isTranscribing ? 'Cancel STT' : 'Speak';
  speakBtn.setAttribute('aria-pressed', String(isListening || isTranscribing));

  const muteBtn = document.getElementById('mute-btn');
  muteBtn.textContent = eff.muted ? 'Unmute' : 'Mute';
  muteBtn.setAttribute('aria-pressed', String(eff.muted));

  const stopBtn = document.getElementById('stop-btn');
  const canStop = eff.state !== 'idle' && eff.state !== 'complete';
  stopBtn.hidden = !canStop;
  stopBtn.textContent = eff.state === 'speaking' ? 'Interrupt' : 'Stop';

  overlayState.activeCancelTaskId = eff.activeTask ? eff.activeTask.task_id : null;

  const approvalPanel = document.getElementById('approval-panel');
  if (eff.approvalTask && eff.approvalTask.pending_approval) {
    overlayState.activeApprovalTaskId = eff.approvalTask.task_id;
    document.getElementById('approval-risk').textContent = eff.approvalTask.pending_approval.risk_level;
    document.getElementById('approval-summary').textContent = eff.approvalTask.pending_approval.summary;
    approvalPanel.hidden = false;
  } else {
    overlayState.activeApprovalTaskId = null;
    approvalPanel.hidden = true;
  }

  if (eff.transcript && eff.transcript !== overlayState.lastTranscript) {
    overlayState.lastTranscript = eff.transcript;
    showInputForm(eff.transcript);
    setFeedback('Transcript ready — edit or press Send.');
  }
}

async function pollSnapshot() {
  try {
    overlayState.snapshot = await ipc('dashboard.snapshot');
    renderOverlay();
  } catch (err) {
    document.getElementById('overlay-shell').dataset.state = 'error';
    document.getElementById('state-chip').textContent = 'Disconnected';
    document.getElementById('status-detail').textContent = err.message;
  }
}

document.getElementById('speak-btn').addEventListener('click', async () => {
  const currentState = overlayState.snapshot?.voice?.overlay?.state;
  const isActiveVoice = ['listening', 'wake_detected', 'transcribing'].includes(currentState);
  try {
    const res = await ipc(isActiveVoice ? 'voice.session.stop' : 'voice.session.start');
    if (overlayState.snapshot?.voice && res.overlay) {
      overlayState.snapshot.voice.overlay = res.overlay;
      renderOverlay();
    }
    setFeedback(`Voice: ${res.overlay.label}`);
    await pollSnapshot();
  } catch (err) {
    setFeedback(`Voice unavailable: ${err.message}`);
  }
});

document.getElementById('mute-btn').addEventListener('click', async () => {
  const currentlyMuted = Boolean(
    overlayState.snapshot?.voice?.overlay?.muted || overlayState.snapshot?.voice?.config?.muted
  );
  try {
    await ipc('voice.config.set', { muted: !currentlyMuted });
    setFeedback(!currentlyMuted ? 'Microphone muted.' : 'Microphone unmuted.');
    await pollSnapshot();
  } catch (err) {
    setFeedback(`Mute toggle failed: ${err.message}`);
  }
});

document.getElementById('type-btn').addEventListener('click', () => {
  const form = document.getElementById('overlay-form');
  if (form.hidden) {
    showInputForm();
  } else {
    hideInputForm();
  }
});

document.getElementById('hide-input-btn').addEventListener('click', hideInputForm);

document.getElementById('overlay-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const input = document.getElementById('overlay-input');
  const text = input.value.trim();
  if (!text) return;
  try {
    const res = await ipc('task.submit', { task: text });
    input.value = '';
    hideInputForm();
    setFeedback(`Submitted ${res.task_id}`);
    await pollSnapshot();
  } catch (err) {
    setFeedback(`Error: ${err.message}`);
  }
});

async function stopOrCancel() {
  try {
    await ipc('voice.session.stop');
    if (overlayState.activeCancelTaskId) {
      await ipc('task.cancel', { task_id: overlayState.activeCancelTaskId });
    }
    setFeedback('Stopped.');
    await pollSnapshot();
  } catch (err) {
    setFeedback(`Stop failed: ${err.message}`);
  }
}

document.getElementById('stop-btn').addEventListener('click', stopOrCancel);

async function decideApproval(decision) {
  if (!overlayState.activeApprovalTaskId) return;
  try {
    await ipc('task.approve', {
      task_id: overlayState.activeApprovalTaskId,
      decision,
    });
    setFeedback(`Decision recorded: ${decision}`);
    await pollSnapshot();
  } catch (err) {
    setFeedback(`Approval error: ${err.message}`);
  }
}

document.getElementById('approve-btn').addEventListener('click', () => decideApproval('approve'));
document.getElementById('deny-btn').addEventListener('click', () => decideApproval('deny'));
document.getElementById('approval-cancel-btn').addEventListener('click', () => decideApproval('cancel'));

document.getElementById('open-dashboard-btn').addEventListener('click', () => {
  window.open('/', 'forgeos-control-center');
});

// Keyboard accessibility: Escape stops immediately; '/' opens text input; 'm' toggles mute
document.addEventListener('keydown', (e) => {
  const tag = (e.target && e.target.tagName) || '';
  const typing = tag === 'INPUT' || tag === 'TEXTAREA';
  if (e.key === 'Escape') {
    if (typing) {
      hideInputForm();
    } else {
      stopOrCancel();
    }
  } else if (!typing && e.key === '/') {
    e.preventDefault();
    showInputForm();
  } else if (!typing && e.key.toLowerCase() === 'm') {
    document.getElementById('mute-btn').click();
  }
});

pollSnapshot();
setInterval(pollSnapshot, 1000);
