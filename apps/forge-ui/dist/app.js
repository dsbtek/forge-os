const state = { snapshot: null, activeTab: 'home', lastTranscript: null, lastAssistantReply: null };

async function api(kind, payload = {}) {
  const res = await fetch('/api/ipc', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ kind, payload }),
  });
  const data = await res.json();
  if (!data.ok) throw new Error(data.error || 'IPC request failed');
  return data.data;
}

function badgeClass(taskState) {
  if (taskState === 'verified') return 'badge-ok';
  if (taskState === 'partial' || taskState === 'awaiting_approval' || taskState === 'cancelled') return 'badge-warn';
  if (taskState === 'failed') return 'badge-err';
  return 'badge-info';
}

function escapeHtml(str) {
  return String(str ?? '').replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
}

function renderTaskCard(task) {
  const approvalHtml = task.pending_approval
    ? `<div class="list-item">
         <div><strong>Approval required [${escapeHtml(task.pending_approval.risk_level)}]</strong>: ${escapeHtml(task.pending_approval.summary)}</div>
         <div class="row-between">
           <button class="btn btn-success" data-approve="${escapeHtml(task.task_id)}" data-decision="approve">Approve</button>
           <button class="btn btn-secondary" data-approve="${escapeHtml(task.task_id)}" data-decision="deny">Deny</button>
           <button class="btn btn-danger" data-approve="${escapeHtml(task.task_id)}" data-decision="cancel">Cancel</button>
         </div>
       </div>`
    : '';
  const cancelable = !['verified', 'partial', 'failed', 'cancelled'].includes(task.state);
  const cancelBtn = cancelable
    ? `<button class="btn btn-danger" data-cancel="${escapeHtml(task.task_id)}">Cancel</button>`
    : '';
  const summary = task.report?.summary ? `<div class="small muted">${escapeHtml(task.report.summary)}</div>` : '';
  const reason = task.report?.reason ? `<div class="small" style="color:var(--warning)">Detail: ${escapeHtml(task.report.reason)}</div>` : '';
  const question = task.report?.pending_question ? `<div class="small" style="color:var(--primary)">Question: ${escapeHtml(task.report.pending_question)}</div>` : '';
  const subtasksList = (task.report?.subtasks && task.report.subtasks.length)
    ? task.report.subtasks
    : (task.subtasks || []);
  const subtasksHtml = subtasksList.length
    ? `<div class="subtask-list" style="margin-top:6px;padding-left:10px;border-left:2px solid var(--border)">
         ${subtasksList.map((st) => `
           <div class="small" style="margin:3px 0">
             <span class="badge badge-info">${escapeHtml(st.role)}</span>
             <span class="badge ${badgeClass(st.status)}">${escapeHtml(st.status)}</span>
             <strong>${escapeHtml(st.subtask_id)}</strong>
             ${st.summary ? `<span class="muted"> — ${escapeHtml(st.summary)}</span>` : ''}
           </div>
         `).join('')}
       </div>`
    : '';
  return `<div class="list-item">
    <div class="row-between">
      <strong>${escapeHtml(task.task_id)}</strong>
      <div><span class="badge ${badgeClass(task.state)}">${escapeHtml(task.state)}</span> ${cancelBtn}</div>
    </div>
    ${summary}
    ${reason}
    ${question}
    ${subtasksHtml}
    ${approvalHtml}
  </div>`;
}

function render() {
  const snap = state.snapshot;
  if (!snap) return;

  document.getElementById('service-pill').textContent = `Service OK · PID ${snap.service.pid} · up ${snap.service.uptime_seconds}s`;
  document.getElementById('model-badge').textContent = `Model: ${snap.service.model}`;
  document.getElementById('nav-task-badge').textContent = String(snap.service.active_tasks);

  const overlay = snap.voice?.overlay;
  document.getElementById('overlay-badge').textContent = overlay ? `Voice: ${overlay.label}` : 'Voice: Unavailable';
  const voiceBtn = document.getElementById('voice-toggle-btn');
  if (overlay && voiceBtn) {
    const isListening = overlay.state === 'listening' || overlay.state === 'wake_detected';
    const isTranscribing = overlay.state === 'transcribing';
    const isSpeaking = overlay.state === 'speaking';
    voiceBtn.textContent = isListening
      ? 'Stop Mic'
      : isTranscribing
        ? 'Cancel STT'
        : isSpeaking
          ? 'Interrupt'
          : 'Voice';
    voiceBtn.setAttribute('aria-pressed', String(isListening || isTranscribing || isSpeaking));
    if (overlay.transcript && overlay.transcript !== state.lastTranscript) {
      state.lastTranscript = overlay.transcript;
      document.getElementById('submit-feedback').textContent =
        `Heard: "${overlay.transcript}"`;
    }
    if (overlay.assistant_reply && overlay.assistant_reply !== state.lastAssistantReply) {
      state.lastAssistantReply = overlay.assistant_reply;
      document.getElementById('submit-feedback').textContent =
        `Supervisor: ${overlay.assistant_reply}`;
    }
  }
  document.getElementById('cloud-status-pill').textContent = snap.cloud_learning?.enabled ? 'On' : 'Off';

  // Agent status panel driven strictly by latest active task
  const tasks = snap.tasks || [];
  const activeTask = [...tasks].reverse().find((t) => !['verified', 'partial', 'failed', 'cancelled'].includes(t.state));
  const stepsEl = document.querySelectorAll('#agent-status-steps li');
  stepsEl.forEach((li) => li.classList.remove('current', 'done'));
  const noteEl = document.getElementById('agent-status-note');
  if (activeTask) {
    noteEl.textContent = `Active task ${activeTask.task_id} (${activeTask.state})`;
    stepsEl.forEach((li) => {
      if (li.dataset.step === activeTask.state) li.classList.add('current');
    });
  } else {
    noteEl.textContent = tasks.length ? `Last task: ${tasks[tasks.length - 1].task_id} (${tasks[tasks.length - 1].state})` : 'Idle — no active task.';
  }

  // Memory stats (real counts only)
  const ms = snap.memory_stats;
  document.getElementById('stat-semantic').textContent = ms ? String(ms.semantic) : 'Unavailable';
  document.getElementById('stat-episodic').textContent = ms ? String(ms.episodic) : 'Unavailable';
  document.getElementById('stat-learning').textContent = ms ? String(ms.learning_evidence) : 'Unavailable';

  // Health summary (no simulated CPU/RAM percentages)
  document.getElementById('health-summary').textContent =
    `Status: ${snap.service.status} · Active tasks: ${snap.service.active_tasks} · Total tasks: ${snap.service.total_tasks} · CPU/RAM telemetry: Unavailable`;

  // Recent & full tasks
  const reversed = [...tasks].reverse();
  const emptyTasks = '<p class="muted">No tasks recorded in this service session.</p>';
  document.getElementById('recent-tasks').innerHTML = reversed.slice(0, 5).map(renderTaskCard).join('') || emptyTasks;
  document.getElementById('tasks-full-list').innerHTML = reversed.map(renderTaskCard).join('') || emptyTasks;

  // Skills
  const skillsHtml = (snap.skills || []).map((s) => {
    const allowed = s.policy_status === 'allowed';
    return `<div class="list-item">
      <div class="row-between">
        <strong>${escapeHtml(s.name)}@${escapeHtml(s.version)}</strong>
        <span class="badge ${allowed ? 'badge-ok' : 'badge-warn'}">${allowed ? 'allowed' : 'policy-refused'}</span>
      </div>
      <div class="small muted">${escapeHtml(s.description)}</div>
      <div class="small muted">Risk: ${escapeHtml(s.risk_level)} · Capabilities: ${escapeHtml((s.capabilities || []).join(', '))}</div>
    </div>`;
  }).join('') || '<p class="muted">No v2 skills discovered.</p>';
  document.getElementById('skills-list').innerHTML = skillsHtml;

  // Learning
  document.getElementById('learning-details').innerHTML = `
    <div class="list-item">
      <div class="row-between"><strong>Cloud Contribution</strong><span class="badge badge-muted">${escapeHtml(snap.cloud_learning.status)}</span></div>
      <div class="small muted">Pending uploads: ${snap.cloud_learning.pending_uploads}</div>
    </div>`;

  // System JSON
  document.getElementById('system-json').textContent = JSON.stringify({
    service: snap.service,
    voice: snap.voice,
    platform: snap.platform,
  }, null, 2);

  // Voice settings toggles (skip overwriting while user is editing wake phrase input)
  const vc = snap.voice?.config;
  const activeEl = document.activeElement;
  const editingWakePhrase = activeEl && activeEl.id === 'wake-phrase-input';
  if (vc && !editingWakePhrase) {
    const toggleRow = (label, field, enabled) => `<div class="list-item"><div class="row-between">
      <span><strong>${label}</strong> <span class="badge ${enabled ? 'badge-ok' : 'badge-muted'}">${enabled ? 'enabled' : 'disabled'}</span></span>
      <button class="btn ${enabled ? 'btn-secondary' : 'btn-primary'}" data-voice-field="${field}" data-voice-val="${!enabled}">${enabled ? 'Disable' : 'Enable'}</button>
    </div></div>`;
    const wakePhraseRow = `<div class="list-item"><div class="row-between" style="gap:10px;flex-wrap:wrap">
      <label for="wake-phrase-input"><strong>Wake Phrase</strong></label>
      <div style="display:flex;gap:8px;align-items:center">
        <input id="wake-phrase-input" type="text" value="${escapeHtml(vc.wake_phrase)}" maxlength="64" style="min-width:180px" />
        <button id="save-wake-phrase-btn" class="btn btn-primary" type="button">Save</button>
      </div>
    </div></div>`;
    document.getElementById('voice-settings-list').innerHTML = [
      toggleRow('Speech-to-Text (STT)', 'stt_enabled', vc.stt_enabled),
      toggleRow('Text-to-Speech (TTS)', 'tts_enabled', vc.tts_enabled),
      toggleRow(`Wake Word ("${escapeHtml(vc.wake_phrase)}")`, 'wake_enabled', vc.wake_enabled),
      wakePhraseRow,
      toggleRow('Microphone Mute', 'muted', vc.muted),
    ].join('');
  }

  // Voice commands catalog
  const voiceCmdsEl = document.getElementById('voice-commands-list');
  if (voiceCmdsEl) {
    const cmds = snap.voice?.commands || [];
    voiceCmdsEl.innerHTML = cmds.map((c) => `<div class="list-item">
      <div class="row-between">
        <strong>${escapeHtml(c.phrase)}</strong>
        <span class="small muted">${escapeHtml(c.action)}</span>
      </div>
    </div>`).join('') || '<p class="muted">No voice commands registered.</p>';
  }

  // Policies
  document.getElementById('policies-list').innerHTML = (snap.policies || []).map((p) => {
    const cls = p.mode === 'disabled' ? 'badge-muted' : p.mode === 'ask' ? 'badge-warn' : 'badge-ok';
    return `<div class="list-item"><div class="row-between"><code>${escapeHtml(p.tool)}</code><span class="badge ${cls}">${escapeHtml(p.mode)}</span></div></div>`;
  }).join('');
}

async function refresh() {
  try {
    state.snapshot = await api('dashboard.snapshot');
    render();
  } catch (err) {
    document.getElementById('service-pill').textContent = `Service disconnected: ${err.message}`;
  }
}

document.querySelectorAll('.nav-btn').forEach((btn) => {
  btn.addEventListener('click', () => {
    const tab = btn.dataset.tab;
    state.activeTab = tab;
    document.querySelectorAll('.nav-btn').forEach((b) => {
      const active = b.dataset.tab === tab;
      b.classList.toggle('active', active);
      b.setAttribute('aria-selected', String(active));
    });
    document.querySelectorAll('.tab-panel').forEach((panel) => {
      const active = panel.id === `tab-${tab}`;
      panel.hidden = !active;
      panel.classList.toggle('active', active);
    });
  });
});

document.getElementById('task-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const input = document.getElementById('task-input');
  const feedback = document.getElementById('submit-feedback');
  const text = input.value.trim();
  if (!text) return;
  try {
    const res = await api('task.submit', { task: text });
    feedback.textContent = `Submitted task ${res.task_id}`;
    input.value = '';
    await refresh();
  } catch (err) {
    feedback.textContent = `Error: ${err.message}`;
  }
});

document.getElementById('voice-toggle-btn').addEventListener('click', async () => {
  const feedback = document.getElementById('submit-feedback');
  const currentState = state.snapshot?.voice?.overlay?.state;
  const isActiveVoice = ['listening', 'wake_detected', 'transcribing', 'speaking'].includes(currentState);
  try {
    const res = await api(isActiveVoice ? 'voice.session.stop' : 'voice.session.start');
    if (state.snapshot?.voice && res.overlay) {
      state.snapshot.voice.overlay = res.overlay;
      render();
    }
    feedback.textContent = `Voice state: ${res.overlay.label}`;
    await refresh();
  } catch (err) {
    feedback.textContent = `Voice: ${err.message}`;
  }
});

document.getElementById('memory-search-form').addEventListener('submit', async (e) => {
  e.preventDefault();
  const q = document.getElementById('memory-query').value.trim();
  const out = document.getElementById('memory-results');
  if (!q) return;
  try {
    const res = await api('memory.search', { query: q, limit: 20 });
    const records = res.records || [];
    out.innerHTML = records.map((r) => `<div class="list-item">
      <div class="row-between"><strong>${escapeHtml(r.id)}</strong><span class="badge badge-info">${escapeHtml(r.kind)}</span></div>
      <div>${escapeHtml(r.content)}</div>
      <div class="small muted">Scope: ${escapeHtml(r.scope)} · Provenance: ${escapeHtml(r.provenance)}</div>
    </div>`).join('') || '<p class="muted">No matching memory records.</p>';
  } catch (err) {
    out.innerHTML = `<p class="muted">Search error: ${escapeHtml(err.message)}</p>`;
  }
});

document.body.addEventListener('click', async (e) => {
  const approveId = e.target.dataset?.approve;
  if (approveId) {
    await api('task.approve', { task_id: approveId, decision: e.target.dataset.decision });
    await refresh();
    return;
  }
  const cancelId = e.target.dataset?.cancel;
  if (cancelId) {
    await api('task.cancel', { task_id: cancelId });
    await refresh();
    return;
  }
  const voiceField = e.target.dataset?.voiceField;
  if (voiceField) {
    const val = e.target.dataset.voiceVal === 'true';
    await api('voice.config.set', { [voiceField]: val });
    await refresh();
    return;
  }
  if (e.target.id === 'save-wake-phrase-btn') {
    const input = document.getElementById('wake-phrase-input');
    const phrase = input ? input.value.trim() : '';
    if (phrase.length >= 2) {
      await api('voice.config.set', { wake_phrase: phrase });
      await refresh();
    }
  }
});

document.getElementById('open-overlay-btn').addEventListener('click', () => {
  window.open('/overlay', 'forgeos-ambient-overlay', 'width=460,height=280,resizable=yes');
});

document.getElementById('refresh-btn').addEventListener('click', refresh);

refresh();
setInterval(refresh, 1500);
