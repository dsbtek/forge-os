const overlayState = {
  snapshot: null,
  lastTranscript: null,
  lastAssistantReply: null,
  activeApprovalTaskId: null,
  activeCancelTaskId: null,
  effectiveState: 'idle',
  audioLevel: 0,
  displayLevel: 0,
  phase: 0,
  rafId: null,
  reducedMotion: window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches,
};

const PALETTES = {
  idle: [[90, 115, 158], [56, 89, 140], [76, 87, 143], [51, 112, 148]],
  wake_detected: [[14, 165, 255], [99, 102, 241], [168, 85, 247], [45, 212, 191]],
  listening: [[14, 165, 255], [99, 102, 241], [168, 85, 247], [45, 212, 191]],
  transcribing: [[14, 165, 255], [64, 143, 250], [128, 107, 245], [45, 212, 191]],
  planning: [[99, 102, 241], [168, 85, 247], [56, 140, 250], [140, 92, 245]],
  verifying: [[99, 102, 241], [45, 212, 191], [148, 92, 245], [14, 165, 255]],
  executing: [[14, 165, 255], [45, 212, 191], [99, 102, 241], [14, 199, 242]],
  speaking: [[14, 165, 255], [45, 212, 191], [168, 85, 247], [99, 102, 241]],
  awaiting_approval: [[245, 158, 11], [251, 191, 36], [234, 115, 20], [250, 173, 51]],
  complete: [[16, 185, 129], [45, 212, 191], [14, 165, 217], [31, 199, 148]],
  error: [[239, 68, 68], [251, 113, 133], [220, 46, 76], [242, 89, 64]],
  cancelled: [[245, 158, 11], [191, 133, 56], [217, 128, 31], [153, 117, 71]],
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

function drawSiriOrb() {
  const canvas = document.getElementById('siri-orb');
  if (!canvas) return;
  const ctx = canvas.getContext('2d');
  const w = canvas.width;
  const h = canvas.height;
  const cx = w / 2;
  const cy = h / 2;
  const st = overlayState.effectiveState;
  const active = !['idle', 'complete', 'cancelled', 'error'].includes(st);
  const palette = PALETTES[st] || PALETTES.idle;
  const t = overlayState.reducedMotion ? 0 : overlayState.phase;
  const level = Math.max(0, Math.min(1, overlayState.displayLevel));

  ctx.clearRect(0, 0, w, h);

  const pulse = active ? 0.14 * level + 0.04 * Math.sin(t * 2.2) : 0;
  const baseR = w * (0.36 + 0.05 * pulse);

  // Outer glow halo
  const [r0, g0, b0] = palette[0];
  const haloR = w * (0.48 + 0.02 * level);
  const halo = ctx.createRadialGradient(cx, cy, baseR * 0.55, cx, cy, haloR);
  halo.addColorStop(0, `rgba(${r0},${g0},${b0},${active ? 0.34 + 0.25 * level : 0.16})`);
  halo.addColorStop(1, `rgba(${r0},${g0},${b0},0)`);
  ctx.fillStyle = halo;
  ctx.beginPath();
  ctx.arc(cx, cy, haloR, 0, Math.PI * 2);
  ctx.fill();

  // Clipped glass sphere
  ctx.save();
  ctx.beginPath();
  ctx.arc(cx, cy, baseR, 0, Math.PI * 2);
  ctx.clip();

  const core = ctx.createRadialGradient(cx - baseR * 0.25, cy - baseR * 0.25, 3, cx, cy, baseR);
  core.addColorStop(0, 'rgba(28, 43, 76, 0.96)');
  core.addColorStop(1, 'rgba(8, 13, 28, 0.98)');
  ctx.fillStyle = core;
  ctx.fillRect(0, 0, w, h);

  // Additive rotating Siri fluid petals
  ctx.globalCompositeOperation = 'lighter';
  const orbitScale = baseR * (active ? 0.26 + 0.16 * level : 0.16);
  const blobR = baseR * (active ? 0.76 + 0.18 * level : 0.64);
  palette.forEach(([pr, pg, pb], idx) => {
    const ang = t * (1.1 + idx * 0.35) + idx * (Math.PI / 2);
    const ox = cx + Math.cos(ang) * orbitScale * (idx % 2 === 0 ? 1 : 0.8);
    const oy = cy + Math.sin(ang * 1.15) * orbitScale;
    const peak = active ? 0.62 + 0.24 * level : 0.34;
    const g = ctx.createRadialGradient(ox, oy, 2, ox, oy, blobR);
    g.addColorStop(0, `rgba(${pr},${pg},${pb},${peak})`);
    g.addColorStop(0.55, `rgba(${pr},${pg},${pb},${peak * 0.42})`);
    g.addColorStop(1, `rgba(${pr},${pg},${pb},0)`);
    ctx.fillStyle = g;
    ctx.beginPath();
    ctx.arc(ox, oy, blobR, 0, Math.PI * 2);
    ctx.fill();
  });

  // Integrated subtle sine-wave shimmer ribbon
  if (['listening', 'speaking', 'wake_detected', 'transcribing'].includes(st)) {
    const amp = baseR * (0.14 + 0.34 * (st === 'listening' ? level : 0.35 + 0.25 * Math.abs(Math.sin(t * 2.4))));
    const waves = [
      { color: 'rgba(140, 235, 255, 0.78)', freq: 2.2, speed: 3.6, width: 3.5 },
      { color: 'rgba(194, 143, 255, 0.55)', freq: 3.1, speed: -2.9, width: 2.4 },
    ];
    waves.forEach((wave, wi) => {
      ctx.strokeStyle = wave.color;
      ctx.lineWidth = wave.width;
      ctx.beginPath();
      const steps = 32;
      for (let i = 0; i <= steps; i++) {
        const u = i / steps;
        const x = cx - baseR + u * 2 * baseR;
        const env = Math.pow(Math.sin(u * Math.PI), 1.5);
        const y = cy + Math.sin(u * Math.PI * wave.freq + t * wave.speed + wi) * amp * env;
        if (i === 0) ctx.moveTo(x, y);
        else ctx.lineTo(x, y);
      }
      ctx.stroke();
    });
  }

  // Specular glass highlight
  ctx.globalCompositeOperation = 'source-over';
  const spec = ctx.createRadialGradient(
    cx - baseR * 0.32, cy - baseR * 0.36, 2,
    cx - baseR * 0.28, cy - baseR * 0.28, baseR * 0.65
  );
  spec.addColorStop(0, 'rgba(255,255,255,0.42)');
  spec.addColorStop(0.5, 'rgba(255,255,255,0.08)');
  spec.addColorStop(1, 'rgba(255,255,255,0)');
  ctx.fillStyle = spec;
  ctx.fillRect(0, 0, w, h);
  ctx.restore();

  // Luminous rim
  ctx.strokeStyle = `rgba(${r0},${g0},${b0},${active ? 0.75 : 0.35})`;
  ctx.lineWidth = 2;
  ctx.beginPath();
  ctx.arc(cx, cy, baseR, 0, Math.PI * 2);
  ctx.stroke();
}

function startOrStopAnimation() {
  const active = !['idle', 'complete', 'cancelled', 'error'].includes(overlayState.effectiveState);
  if (!active || overlayState.reducedMotion) {
    if (overlayState.rafId !== null) {
      cancelAnimationFrame(overlayState.rafId);
      overlayState.rafId = null;
    }
    drawSiriOrb();
    return;
  }
  if (overlayState.rafId === null) {
    const tick = () => {
      overlayState.displayLevel += (overlayState.audioLevel - overlayState.displayLevel) * 0.3;
      overlayState.phase += 0.045;
      drawSiriOrb();
      overlayState.rafId = requestAnimationFrame(tick);
    };
    overlayState.rafId = requestAnimationFrame(tick);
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
    audio_level: 0,
    transcript: null,
    assistant_reply: null,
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
      audioLevel: Number(voiceOverlay.audio_level || 0),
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
          ? `"${voiceOverlay.transcript}"`
          : voiceOverlay.mic_active
            ? 'Listening...'
            : `${voiceOverlay.label}...`,
      micActive: voiceOverlay.mic_active,
      muted: voiceOverlay.muted,
      audioLevel: Number(voiceOverlay.audio_level || 0),
      approvalTask: null,
      activeTask,
      transcript: voiceOverlay.transcript,
    };
  }

  if (activeTask) {
    const taskState = activeTask.state === 'selecting_skills' ? 'planning' : activeTask.state;
    const labels = { planning: 'Thinking', executing: 'Executing', verifying: 'Verifying' };
    return {
      state: taskState,
      label: labels[taskState] || taskState,
      detail: `${labels[taskState] || taskState}... (${activeTask.task_id})`,
      micActive: false,
      muted: voiceOverlay.muted,
      audioLevel: 0,
      approvalTask: null,
      activeTask,
      transcript: voiceOverlay.transcript,
    };
  }

  const wakePhrase = snap.voice?.config?.wake_phrase || 'Hey Forge';
  return {
    state: 'idle',
    label: 'Idle',
    detail: `Say "${wakePhrase}" or tap orb`,
    micActive: false,
    muted: Boolean(voiceOverlay.muted || snap.voice?.config?.muted),
    audioLevel: 0,
    approvalTask: null,
    activeTask: null,
    transcript: voiceOverlay.transcript,
  };
}

function renderOverlay() {
  const snap = overlayState.snapshot;
  if (!snap) return;

  const eff = deriveEffectiveState(snap);
  overlayState.effectiveState = eff.state;
  overlayState.audioLevel = eff.audioLevel;

  const shell = document.getElementById('overlay-shell');
  shell.dataset.state = eff.state;
  document.getElementById('state-chip').textContent = eff.label;
  document.getElementById('status-detail').textContent = eff.detail;

  const micEl = document.getElementById('mic-indicator');
  micEl.textContent = eff.muted ? 'Mic muted' : eff.micActive ? 'Mic active' : 'Mic off';

  const speakBtn = document.getElementById('speak-btn');
  const isActiveVoice = ['listening', 'wake_detected', 'transcribing'].includes(eff.state);
  speakBtn.setAttribute('aria-pressed', String(isActiveVoice));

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
    setFeedback(`Heard: "${eff.transcript}"`);
  }
  const latestReply = snap.voice?.overlay?.assistant_reply;
  if (latestReply && latestReply !== overlayState.lastAssistantReply) {
    overlayState.lastAssistantReply = latestReply;
    setFeedback(latestReply);
  }

  startOrStopAnimation();
}

async function pollSnapshot() {
  try {
    overlayState.snapshot = await ipc('dashboard.snapshot');
    renderOverlay();
  } catch (err) {
    overlayState.effectiveState = 'error';
    overlayState.audioLevel = 0;
    document.getElementById('overlay-shell').dataset.state = 'error';
    document.getElementById('state-chip').textContent = 'Disconnected';
    document.getElementById('status-detail').textContent = err.message;
    startOrStopAnimation();
  }
  const delay = overlayState.effectiveState === 'idle' ? 900 : 150;
  setTimeout(pollSnapshot, delay);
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
  } catch (err) {
    setFeedback(`Mute toggle failed: ${err.message}`);
  }
});

document.getElementById('type-btn').addEventListener('click', () => {
  const form = document.getElementById('overlay-form');
  if (form.hidden) showInputForm();
  else hideInputForm();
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
  } catch (err) {
    setFeedback(`Stop failed: ${err.message}`);
  }
}

document.getElementById('stop-btn').addEventListener('click', stopOrCancel);

async function decideApproval(decision) {
  if (!overlayState.activeApprovalTaskId) return;
  try {
    await ipc('task.approve', { task_id: overlayState.activeApprovalTaskId, decision });
    setFeedback(`Decision recorded: ${decision}`);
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

document.addEventListener('keydown', (e) => {
  const tag = (e.target && e.target.tagName) || '';
  const typing = tag === 'INPUT' || tag === 'TEXTAREA';
  if (e.key === 'Escape') {
    if (typing) hideInputForm();
    else stopOrCancel();
  } else if (!typing && e.key === '/') {
    e.preventDefault();
    showInputForm();
  } else if (!typing && e.key.toLowerCase() === 'm') {
    document.getElementById('mute-btn').click();
  }
});

drawSiriOrb();
pollSnapshot();
