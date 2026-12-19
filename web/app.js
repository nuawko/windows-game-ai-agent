(() => {
  'use strict';

  const $ = (id) => document.getElementById(id);
  const viewTitles = { overview: 'Обзор', memory: 'Память', journal: 'Журнал', settings: 'Настройки AI' };
  const statusLabels = {
    idle: 'Остановлен', running: 'Работает', awaiting_approval: 'Ждёт подтверждения',
    paused: 'На паузе', finished: 'Завершён', error: 'Ошибка'
  };
  const updateLabels = {
    unsupported: 'Недоступно', disabled: 'Выключено', idle: 'Актуально',
    checking: 'Проверка…', available: 'Доступно', downloading: 'Загрузка…',
    deferred: 'Отложено', restarting: 'Перезапуск…', error: 'Ошибка'
  };
  let appState = null;
  let settingsDirty = false;
  let screenLoading = false;
  let screenSequence = 0;

  async function api(path, options = {}) {
    const opts = { ...options, headers: { ...(options.headers || {}) } };
    if (opts.body && !opts.headers['Content-Type']) opts.headers['Content-Type'] = 'application/json';
    const response = await fetch(path, opts);
    const text = await response.text();
    let data = {};
    if (text) {
      try { data = JSON.parse(text); } catch (_) { data = { error: text }; }
    }
    if (!response.ok) throw new Error(data.error || `HTTP ${response.status}`);
    return data;
  }

  function toast(message, type = 'success') {
    const node = document.createElement('div');
    node.className = `toast ${type === 'error' ? 'error' : ''}`;
    node.textContent = message;
    $('toast-container').appendChild(node);
    window.setTimeout(() => node.remove(), 5200);
  }

  function escapeHtml(value) {
    return String(value ?? '').replace(/[&<>"']/g, (character) => ({
      '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'
    })[character]);
  }

  function formatTime(value) {
    if (!value) return '—';
    const date = new Date(value);
    return Number.isNaN(date.getTime()) ? '—' : date.toLocaleTimeString('ru-RU', { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  }

  function setConnection(online) {
    const pill = $('connection-pill');
    pill.classList.toggle('offline', !online);
    pill.innerHTML = `<span class="pulse-dot"></span> ${online ? 'Сервер на связи' : 'Сервер недоступен'}`;
  }

  function switchView(view) {
    if (!viewTitles[view]) return;
    document.querySelectorAll('.view').forEach((node) => node.classList.toggle('active', node.id === `view-${view}`));
    document.querySelectorAll('.nav-item').forEach((node) => node.classList.toggle('active', node.dataset.view === view));
    $('page-title').textContent = viewTitles[view];
    if (view === 'settings' && appState && !settingsDirty) fillSettings(appState.config);
  }

  function actionSummary(action) {
    if (!action) return 'Действие';
    switch (action.type) {
      case 'click': return `Клик по (${action.x}, ${action.y})`;
      case 'move': return `Курсор в (${action.x}, ${action.y})`;
      case 'drag': return `Перетаскивание (${action.from_x}, ${action.from_y}) → (${action.to_x}, ${action.to_y})`;
      case 'scroll': return `Прокрутка ${action.direction} в (${action.x}, ${action.y})`;
      case 'key': return `Клавиши: ${(action.keys || []).join(' + ')}`;
      case 'type': return 'Ввод текста';
      case 'wait': return `Пауза ${action.milliseconds} мс`;
      case 'observe': return 'Ещё один кадр';
      case 'remember': return `Запомнить: ${action.key}`;
      case 'finish': return 'Завершить задачу';
      default: return action.type || 'Действие';
    }
  }

  function renderProposal(run) {
    const pending = run.pending;
    $('proposal-card').classList.toggle('hidden', !pending);
    $('agent-idle').classList.toggle('hidden', Boolean(pending));
    if (!pending) return;
    $('proposal-type').textContent = pending.action.type;
    $('proposal-title').textContent = actionSummary(pending.action);
    $('proposal-explanation').textContent = pending.explanation || 'Без пояснения';
    $('proposal-json').textContent = JSON.stringify(pending.action, null, 2);
  }

  function memoryItem(item, compact = false) {
    const key = escapeHtml(item.key);
    const value = escapeHtml(item.value);
    if (compact) {
      return `<div class="memory-chip"><strong>${key}</strong><span title="${value}">${value}</span></div>`;
    }
    return `<article class="memory-item"><div class="memory-item-top"><h3>${key}</h3><button class="delete-button" type="button" data-memory-key="${key}" title="Удалить запись" aria-label="Удалить ${key}">×</button></div><p>${value}</p><time>${escapeHtml(formatTime(item.updated_at))}</time></article>`;
  }

  function renderMemories(memories) {
    const items = Array.isArray(memories) ? memories : [];
    $('memory-count').textContent = `${items.length} записей`;
    $('memory-preview').innerHTML = items.length
      ? items.slice(0, 3).map((item) => memoryItem(item, true)).join('')
      : '<div class="empty-state">Пока пусто. Агент может предложить запомнить факт, а вы — добавить его сами.</div>';
    $('memory-list').innerHTML = items.length
      ? items.map((item) => memoryItem(item)).join('')
      : '<div class="empty-state">Здесь появятся факты и заметки агента.</div>';
  }

  function eventRow(event) {
    const kind = event.kind === 'orchestrator_error' ? 'error'
      : ['proposal', 'executed', 'rejected', 'error', 'finished', 'memory'].includes(event.kind) ? event.kind : 'info';
    return `<div class="event-row"><span class="event-dot ${kind}"></span><div class="event-text">${escapeHtml(event.message)}</div><time class="event-time">${escapeHtml(formatTime(event.timestamp))}</time></div>`;
  }

  function renderEvents(events) {
    const items = Array.isArray(events) ? [...events].reverse() : [];
    $('event-preview').innerHTML = items.length
      ? items.slice(0, 6).map(eventRow).join('')
      : '<div class="empty-state">Журнал пока пуст.</div>';
    $('event-list').innerHTML = items.length
      ? items.map(eventRow).join('')
      : '<div class="empty-state">События агента будут появляться здесь.</div>';
  }

  function fillSettings(config) {
    if (!config) return;
    $('endpoint').value = config.endpoint || '';
    $('model').value = config.model || '';
    $('fast-model').value = config.fast_model || '';
    $('system-prompt').value = config.system_prompt || '';
    $('auto-approve').checked = Boolean(config.auto_approve);
    $('orchestrator-mode').checked = Boolean(config.orchestrator_mode);
    $('auto-update').checked = Boolean(config.auto_update);
    $('api-key-status').textContent = config.has_api_key ? '· ключ сохранён' : '· ключ не задан';
  }

  function renderUpdate(update) {
    const status = update || {};
    const state = status.state || 'idle';
    $('update-state').textContent = updateLabels[state] || state;
    $('update-state').className = `status-badge status-update-${state}`;
    $('update-message').textContent = status.message || 'Статус обновления недоступен.';
    $('update-current').textContent = status.current_version || '—';
    $('update-latest').textContent = status.latest_version || '—';
    const busy = ['checking', 'downloading', 'restarting'].includes(state);
    $('check-update').disabled = !status.supported || busy;
    $('auto-update').disabled = !status.supported;
  }

  function render(data) {
    appState = data;
    const run = data.run || {};
    const status = run.status || 'idle';
    $('platform-label').textContent = data.platform || 'Локальный компьютер';
    $('agent-message').textContent = run.message || 'Агент остановлен.';
    $('orchestrator-note').classList.toggle('hidden', !data.config?.orchestrator_mode);
    $('agent-status').textContent = statusLabels[status] || status;
    $('agent-status').className = `status-badge status-${status}`;
    if (document.activeElement !== $('task-input')) $('task-input').value = run.task || '';
    const active = status === 'running' || status === 'awaiting_approval';
    $('start-agent').disabled = active;
    $('pause-agent').disabled = !active;
    $('stop-agent').disabled = status === 'idle';
    renderProposal(run);
    renderMemories(data.memories);
    renderEvents(data.events);
    renderUpdate(data.update);
    if (!settingsDirty) fillSettings(data.config);
  }

  async function loadState({ silent = false } = {}) {
    try {
      const data = await api('/api/state');
      setConnection(true);
      render(data);
    } catch (error) {
      setConnection(false);
      if (!silent) toast(error.message, 'error');
    }
  }

  function setPlaceholder(title, subtitle) {
    const placeholder = $('screen-placeholder');
    placeholder.classList.remove('hidden');
    const strong = placeholder.querySelector('strong');
    const description = placeholder.querySelector('span:last-child');
    if (strong) strong.textContent = title;
    if (description) description.textContent = subtitle;
  }

  function refreshScreen() {
    if (screenLoading) return;
    screenLoading = true;
    const sequence = ++screenSequence;
    const image = $('screen-image');
    setPlaceholder('Захватываем экран…', 'Это может занять несколько секунд');
    image.onload = () => {
      if (sequence !== screenSequence) return;
      screenLoading = false;
      $('screen-placeholder').classList.add('hidden');
      $('screen-size').textContent = `Разрешение: ${image.naturalWidth} × ${image.naturalHeight}`;
      $('screen-updated').textContent = `Обновление: ${new Date().toLocaleTimeString('ru-RU')}`;
    };
    image.onerror = () => {
      if (sequence !== screenSequence) return;
      screenLoading = false;
      setPlaceholder('Экран недоступен', 'Проверьте Windows, права на захват экрана и лог сервера');
      $('screen-updated').textContent = 'Обновление: ошибка';
    };
    image.src = `/api/screen?t=${Date.now()}`;
  }

  async function runAgentAction(path, successMessage) {
    try {
      await api(path, { method: 'POST' });
      if (successMessage) toast(successMessage);
    } catch (error) {
      toast(error.message, 'error');
    } finally {
      await loadState({ silent: true });
      refreshScreen();
    }
  }

  async function startAgent() {
    const task = $('task-input').value.trim();
    if (!task) return toast('Сначала опишите цель сессии.', 'error');
    try {
      await api('/api/agent/start', { method: 'POST', body: JSON.stringify({ task }) });
      toast(appState?.config?.orchestrator_mode
        ? 'Орхестратор запущен. Роли анализируют кадр параллельно.'
        : 'Агент запущен. Первый шаг появится после анализа экрана.');
      await loadState({ silent: true });
      refreshScreen();
    } catch (error) { toast(error.message, 'error'); }
  }

  async function approveAction() {
    const pending = appState?.run?.pending;
    if (!pending) return;
    try {
      await api('/api/agent/approve', { method: 'POST', body: JSON.stringify({ id: pending.id }) });
      toast('Действие подтверждено и выполнено.');
    } catch (error) { toast(error.message, 'error'); }
    finally { await loadState({ silent: true }); refreshScreen(); }
  }

  async function rejectAction() {
    const pending = appState?.run?.pending;
    if (!pending) return;
    try {
      await api('/api/agent/reject', { method: 'POST', body: JSON.stringify({ id: pending.id }) });
      toast('Действие отклонено. Агент приостановлен.');
    } catch (error) { toast(error.message, 'error'); }
    finally { await loadState({ silent: true }); }
  }

  function bindEvents() {
    document.querySelectorAll('.nav-item').forEach((button) => button.addEventListener('click', () => switchView(button.dataset.view)));
    document.querySelectorAll('[data-view-target]').forEach((button) => button.addEventListener('click', () => switchView(button.dataset.viewTarget)));
    $('open-settings').addEventListener('click', () => switchView('settings'));
    $('refresh-screen').addEventListener('click', refreshScreen);
    $('auto-refresh').addEventListener('change', () => { if ($('auto-refresh').checked) refreshScreen(); });
    $('refresh-journal').addEventListener('click', () => loadState());
    $('start-agent').addEventListener('click', startAgent);
    $('pause-agent').addEventListener('click', () => runAgentAction('/api/agent/pause', 'Агент приостановлен.'));
    $('stop-agent').addEventListener('click', () => runAgentAction('/api/agent/stop', 'Сессия остановлена.'));
    $('approve-action').addEventListener('click', approveAction);
    $('reject-action').addEventListener('click', rejectAction);

    $('settings-form').addEventListener('input', () => { settingsDirty = true; });
    $('settings-form').addEventListener('change', () => { settingsDirty = true; });
    $('settings-form').addEventListener('submit', async (event) => {
      event.preventDefault();
      const payload = {
        endpoint: $('endpoint').value,
        model: $('model').value,
        fast_model: $('fast-model').value,
        system_prompt: $('system-prompt').value,
        auto_approve: $('auto-approve').checked,
        orchestrator_mode: $('orchestrator-mode').checked,
        auto_update: $('auto-update').checked,
        api_key: $('api-key').value
      };
      try {
        await api('/api/config', { method: 'POST', body: JSON.stringify(payload) });
        settingsDirty = false;
        $('api-key').value = '';
        $('settings-status').className = 'form-status success';
        $('settings-status').textContent = 'Настройки сохранены локально.';
        toast('Настройки сохранены.');
        await loadState({ silent: true });
      } catch (error) {
        $('settings-status').className = 'form-status error';
        $('settings-status').textContent = error.message;
      }
    });
    $('test-ai').addEventListener('click', async () => {
      if (settingsDirty) return toast('Сначала сохраните изменения настроек.', 'error');
      $('settings-status').className = 'form-status';
      $('settings-status').textContent = 'Отправляем тестовый запрос…';
      try {
        const result = await api('/api/ai/test');
        $('settings-status').className = 'form-status success';
        $('settings-status').textContent = `Endpoint ответил: ${result.message}`;
        toast('Связь с AI endpoint установлена.');
      } catch (error) {
        $('settings-status').className = 'form-status error';
        $('settings-status').textContent = error.message;
      }
    });

    $('check-update').addEventListener('click', async () => {
      const button = $('check-update');
      button.disabled = true;
      $('update-status').className = 'form-status';
      $('update-status').textContent = 'Запрашиваем проверку официальных релизов…';
      try {
        await api('/api/update/check', { method: 'POST' });
        await loadState({ silent: true });
        $('update-status').className = 'form-status success';
        $('update-status').textContent = 'Проверка запущена; статус появится здесь.';
      } catch (error) {
        $('update-status').className = 'form-status error';
        $('update-status').textContent = error.message;
      } finally {
        renderUpdate(appState?.update);
      }
    });

    $('memory-form').addEventListener('submit', async (event) => {
      event.preventDefault();
      try {
        await api('/api/memories', { method: 'POST', body: JSON.stringify({ key: $('memory-key').value, value: $('memory-value').value }) });
        $('memory-form').reset();
        toast('Запись сохранена в память.');
        await loadState({ silent: true });
      } catch (error) { toast(error.message, 'error'); }
    });
    document.addEventListener('click', async (event) => {
      const button = event.target.closest('[data-memory-key]');
      if (!button) return;
      try {
        await api(`/api/memories/${encodeURIComponent(button.dataset.memoryKey)}`, { method: 'DELETE' });
        toast('Запись удалена.');
        await loadState({ silent: true });
      } catch (error) { toast(error.message, 'error'); }
    });

    const stage = $('screen-stage');
    stage.addEventListener('mousemove', (event) => {
      const image = $('screen-image');
      if (!image.src || !image.naturalWidth || !image.naturalHeight) return;
      const rect = image.getBoundingClientRect();
      const scale = Math.min(rect.width / image.naturalWidth, rect.height / image.naturalHeight);
      const width = image.naturalWidth * scale;
      const height = image.naturalHeight * scale;
      const left = rect.left + (rect.width - width) / 2;
      const top = rect.top + (rect.height - height) / 2;
      const x = Math.floor((event.clientX - left) / scale);
      const y = Math.floor((event.clientY - top) / scale);
      if (x >= 0 && y >= 0 && x < image.naturalWidth && y < image.naturalHeight) {
        $('screen-coordinate').textContent = `x: ${x}  y: ${y}`;
      }
    });
    stage.addEventListener('mouseleave', () => { $('screen-coordinate').textContent = 'x: —  y: —'; });
  }

  bindEvents();
  loadState().then(refreshScreen);
  window.setInterval(() => loadState({ silent: true }), 2500);
  window.setInterval(() => {
    if ($('auto-refresh').checked && !document.hidden) refreshScreen();
  }, 5000);
})();
