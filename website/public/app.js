(() => {
  'use strict';

  const root = document.documentElement;
  root.classList.remove('no-js');
  root.classList.add('js');

  const prefersReducedMotion = () =>
    window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  // --- 1. Interactive Court-Side ±Buffer Replay Desk ---
  const desk = document.getElementById('replay-desk');
  const svg = document.getElementById('demo-svg');
  const clockEl = document.getElementById('demo-clock');
  const scrubber = document.getElementById('demo-scrubber');
  const beforeInput = document.getElementById('demo-before');
  const afterInput = document.getElementById('demo-after');
  const beforeOut = document.getElementById('demo-before-out');
  const afterOut = document.getElementById('demo-after-out');
  const windowReadout = document.getElementById('demo-window-readout');
  const svgWindowLabel = document.getElementById('demo-svg-window-label');
  const winRect = document.getElementById('demo-win-rect');
  const winLeft = document.getElementById('demo-win-left');
  const winRight = document.getElementById('demo-win-right');
  const playhead = document.getElementById('demo-playhead');
  const playheadCap = document.getElementById('demo-playhead-cap');
  const ball = document.getElementById('demo-ball');
  const ballHalo = document.getElementById('demo-ball-halo');
  const ballSeamH = document.getElementById('demo-ball-seam-h');
  const ballSeamV = document.getElementById('demo-ball-seam-v');
  const savedMarkers = document.getElementById('demo-saved-markers');

  const playBtn = document.getElementById('demo-play-btn');
  const clipBtn = document.getElementById('demo-clip-btn');
  const clipList = document.getElementById('demo-clip-list');
  const clipCount = document.getElementById('demo-clip-count');
  const toast = document.getElementById('demo-toast');
  const emptyState = document.getElementById('demo-empty-state');
  const restoreBtn = document.getElementById('demo-restore-btn');
  const momentPills = Array.from(document.querySelectorAll('.moment-pill'));

  const DURATION = 90.0;
  const TRACK_X = 32.0;
  const TRACK_W = 576.0;
  const SVG_NS = 'http://www.w3.org/2000/svg';

  const initialClips = [
    { id: 2, name: 'varsity_q4_final_clip_002.mp4', start: 37.5, end: 47.5, focusTime: 42.5 },
    { id: 1, name: 'varsity_q4_final_clip_001.mp4', start: 12.0, end: 22.0, focusTime: 17.0 }
  ];

  let clips = initialClips.map((c) => ({ ...c }));
  let nextClipNumber = 3;
  let currentTime = 42.5;
  let playing = false;
  let rafId = null;
  let lastFrameTs = 0;
  let flashTimer = null;
  let toastTimer = null;

  function formatClock(sec) {
    const clamped = Math.max(0, Math.min(DURATION, sec));
    const mins = Math.floor(clamped / 60);
    const rem = (clamped - mins * 60).toFixed(1).padStart(4, '0');
    return `${String(mins).padStart(2, '0')}:${rem}`;
  }

  function timeToX(sec) {
    const clamped = Math.max(0, Math.min(DURATION, sec));
    return TRACK_X + (clamped / DURATION) * TRACK_W;
  }

  function computeBallPosition(t) {
    // Pass setup (36.0 -> 40.0): wing passer (102, 144) to shooter pocket (206, 96)
    if (t < 40.0) {
      const p = Math.max(0, Math.min(1, (t - 36.0) / 4.0));
      const x = 102 + (206 - 102) * p;
      const y = 144 + (96 - 144) * p;
      return { x, y };
    }
    // Shot arc (40.0 -> 42.5): quadratic Bezier P0=(236, 68), P1=(374, -12), P2=(516, 88)
    if (t <= 42.5) {
      const u = (t - 40.0) / 2.5;
      const inv = 1 - u;
      const x = inv * inv * 236 + 2 * inv * u * 374 + u * u * 516;
      const y = inv * inv * 68 + 2 * inv * u * -12 + u * u * 88;
      return { x, y };
    }
    // Through net & hardwood settle (42.5 -> 48.0)
    const v = Math.min(1, (t - 42.5) / 5.0);
    if (v < 0.35) {
      const k = v / 0.35;
      return { x: 518, y: 88 + k * 52 };
    }
    const b = (v - 0.35) / 0.65;
    const bounce = Math.abs(Math.sin(b * Math.PI * 2)) * (1 - b) * 32;
    return { x: 518 - b * 24, y: 208 - bounce };
  }

  function updateBallSvg(t) {
    if (!ball || !ballHalo || !ballSeamH || !ballSeamV) return;
    const pos = computeBallPosition(t);
    const cx = pos.x.toFixed(1);
    const cy = pos.y.toFixed(1);
    ball.setAttribute('cx', cx);
    ball.setAttribute('cy', cy);
    ballHalo.setAttribute('cx', cx);
    ballHalo.setAttribute('cy', cy);
    ballSeamH.setAttribute('x1', (pos.x - 13).toFixed(1));
    ballSeamH.setAttribute('y1', cy);
    ballSeamH.setAttribute('x2', (pos.x + 13).toFixed(1));
    ballSeamH.setAttribute('y2', cy);
    ballSeamV.setAttribute('x1', cx);
    ballSeamV.setAttribute('y1', (pos.y - 13).toFixed(1));
    ballSeamV.setAttribute('x2', cx);
    ballSeamV.setAttribute('y2', (pos.y + 13).toFixed(1));
  }

  function renderSavedMarkers() {
    if (!savedMarkers) return;
    while (savedMarkers.firstChild) {
      savedMarkers.removeChild(savedMarkers.firstChild);
    }
    clips.forEach((clip, idx) => {
      const x1 = timeToX(clip.start);
      const x2 = timeToX(clip.end);
      const rect = document.createElementNS(SVG_NS, 'rect');
      rect.setAttribute('x', x1.toFixed(1));
      rect.setAttribute('y', '287');
      rect.setAttribute('width', Math.max(4, x2 - x1).toFixed(1));
      rect.setAttribute('height', '3');
      rect.setAttribute('fill', idx === 0 ? '#F5A623' : '#756352');
      savedMarkers.appendChild(rect);
    });
  }

  function updateDeskView() {
    if (!scrubber || !beforeInput || !afterInput) return;
    const before = Number(beforeInput.value) || 0;
    const after = Number(afterInput.value) || 0;
    const start = Math.max(0, currentTime - before);
    const end = Math.min(DURATION, currentTime + after);
    const totalLen = Math.max(0, end - start);

    if (clockEl) clockEl.textContent = formatClock(currentTime);
    if (beforeOut) beforeOut.textContent = `${before}s`;
    if (afterOut) afterOut.textContent = `${after}s`;

    const rangeText = `${start.toFixed(1)}s — ${end.toFixed(1)}s`;
    if (windowReadout) windowReadout.textContent = `Saves ${rangeText}`;
    if (svgWindowLabel) {
      svgWindowLabel.textContent = `Clip window: ${rangeText} (${totalLen.toFixed(1)}s)`;
    }

    const xStart = timeToX(start);
    const xEnd = timeToX(end);
    const xHead = timeToX(currentTime);
    const winW = Math.max(4, xEnd - xStart);

    if (winRect) {
      winRect.setAttribute('x', xStart.toFixed(1));
      winRect.setAttribute('width', winW.toFixed(1));
    }
    if (winLeft) {
      winLeft.setAttribute('x', xStart.toFixed(1));
    }
    if (winRight) {
      winRight.setAttribute('x', Math.max(xStart, xEnd - 4).toFixed(1));
    }
    if (playhead) {
      playhead.setAttribute('x1', xHead.toFixed(1));
      playhead.setAttribute('x2', xHead.toFixed(1));
    }
    if (playheadCap) {
      playheadCap.setAttribute('cx', xHead.toFixed(1));
    }

    if (svg) {
      let phase = 'make';
      if (currentTime < 40.5) phase = 'setup';
      else if (currentTime >= 44.2) phase = 'reaction';
      svg.setAttribute('data-phase', phase);
    }

    momentPills.forEach((pill) => {
      const target = Number(pill.dataset.moment);
      const isMatch = Math.abs(currentTime - target) <= 1.25;
      pill.setAttribute('aria-pressed', isMatch ? 'true' : 'false');
    });

    updateBallSvg(currentTime);
  }

  function stopPlayback() {
    playing = false;
    if (rafId !== null) {
      cancelAnimationFrame(rafId);
      rafId = null;
    }
    if (playBtn) {
      playBtn.setAttribute('aria-pressed', 'false');
      playBtn.textContent = '\u25B6 Play Sequence';
    }
  }

  function stepPlayback(ts) {
    if (!playing) return;
    if (!lastFrameTs) lastFrameTs = ts;
    const dt = Math.min(0.1, (ts - lastFrameTs) / 1000);
    lastFrameTs = ts;

    currentTime += dt * 2.2;
    if (currentTime > 48.0) {
      currentTime = 36.5;
    }
    if (scrubber) {
      scrubber.value = String(Math.round(currentTime * 2) / 2);
    }
    updateDeskView();
    rafId = requestAnimationFrame(stepPlayback);
  }

  function togglePlayback() {
    if (playing) {
      stopPlayback();
      return;
    }
    if (prefersReducedMotion()) {
      // Under reduced motion, step cleanly between the 3 key moments instead of continuous rAF motion
      const stops = [37.5, 42.5, 47.5];
      const nextStop = stops.find((s) => s > currentTime + 0.3) ?? stops[0];
      currentTime = nextStop;
      if (scrubber) scrubber.value = String(currentTime);
      updateDeskView();
      announce(`Jumped to ${nextStop.toFixed(1)}s`);
      return;
    }
    if (currentTime < 36.0 || currentTime > 47.8) {
      currentTime = 36.5;
    }
    playing = true;
    lastFrameTs = 0;
    if (playBtn) {
      playBtn.setAttribute('aria-pressed', 'true');
      playBtn.textContent = '\u23F8 Pause';
    }
    rafId = requestAnimationFrame(stepPlayback);
  }

  function announce(msg) {
    if (!toast) return;
    toast.textContent = msg;
    if (toastTimer) clearTimeout(toastTimer);
    toastTimer = setTimeout(() => {
      toast.textContent = '';
    }, 3600);
  }

  function renderClipList() {
    if (!clipList || !clipCount || !emptyState) return;
    clipCount.textContent = `Sample clips (${clips.length})`;

    while (clipList.firstChild) {
      clipList.removeChild(clipList.firstChild);
    }

    if (clips.length === 0) {
      clipList.hidden = true;
      emptyState.hidden = false;
      renderSavedMarkers();
      return;
    }

    clipList.hidden = false;
    emptyState.hidden = true;

    clips.forEach((clip) => {
      const li = document.createElement('li');
      li.className = 'saved-clip-row';

      const jumpBtn = document.createElement('button');
      jumpBtn.type = 'button';
      jumpBtn.className = 'clip-jump-btn';
      jumpBtn.dataset.jump = String(clip.focusTime);

      const nameSpan = document.createElement('span');
      nameSpan.className = 'clip-filename';
      nameSpan.textContent = clip.name;

      const rangeSpan = document.createElement('span');
      rangeSpan.className = 'clip-range';
      const dur = Math.max(0, clip.end - clip.start).toFixed(1);
      rangeSpan.textContent = `${clip.start.toFixed(1)}s \u2014 ${clip.end.toFixed(1)}s (${dur}s)`;

      jumpBtn.append(nameSpan, rangeSpan);

      const delBtn = document.createElement('button');
      delBtn.type = 'button';
      delBtn.className = 'clip-delete-btn';
      delBtn.dataset.delete = String(clip.id);
      delBtn.setAttribute('aria-label', `Delete clip ${clip.name}`);
      delBtn.textContent = '\u00D7';

      li.append(jumpBtn, delBtn);
      clipList.appendChild(li);
    });

    renderSavedMarkers();
  }

  function triggerSaveClip() {
    if (!beforeInput || !afterInput) return;
    const before = Number(beforeInput.value) || 0;
    const after = Number(afterInput.value) || 0;
    const start = Math.max(0, currentTime - before);
    const end = Math.min(DURATION, currentTime + after);
    if (end <= start) {
      announce('Choose a longer clip or move the playhead.');
      return;
    }
    const filename = `varsity_q4_final_clip_${String(nextClipNumber).padStart(3, '0')}.mp4`;
    const id = nextClipNumber;
    nextClipNumber += 1;

    clips.unshift({
      id,
      name: filename,
      start,
      end,
      focusTime: currentTime
    });
    // The demo tray keeps only the five most recent examples.
    if (clips.length > 5) clips.length = 5;

    renderClipList();
    announce(`Saved ${filename} (${start.toFixed(1)}s\u2013${end.toFixed(1)}s)`);

    if (desk) {
      desk.setAttribute('data-flashing', 'true');
      if (flashTimer) clearTimeout(flashTimer);
      flashTimer = setTimeout(() => {
        desk.removeAttribute('data-flashing');
      }, prefersReducedMotion() ? 120 : 420);
    }
  }

  if (scrubber) {
    scrubber.addEventListener('input', () => {
      stopPlayback();
      currentTime = Number(scrubber.value) || 0;
      updateDeskView();
    });
  }

  if (beforeInput) {
    beforeInput.addEventListener('input', updateDeskView);
  }
  if (afterInput) {
    afterInput.addEventListener('input', updateDeskView);
  }

  if (playBtn) {
    playBtn.addEventListener('click', togglePlayback);
  }

  if (clipBtn) {
    clipBtn.addEventListener('click', triggerSaveClip);
  }

  momentPills.forEach((pill) => {
    pill.addEventListener('click', () => {
      stopPlayback();
      currentTime = Number(pill.dataset.moment) || 42.5;
      if (scrubber) scrubber.value = String(currentTime);
      updateDeskView();
    });
  });

  if (clipList) {
    clipList.addEventListener('click', (e) => {
      const target = e.target;
      if (!(target instanceof HTMLElement)) return;

      const delBtn = target.closest('[data-delete]');
      if (delBtn instanceof HTMLElement) {
        const id = Number(delBtn.dataset.delete);
        const removed = clips.find((c) => c.id === id);
        clips = clips.filter((c) => c.id !== id);
        renderClipList();
        if (removed) announce(`Deleted ${removed.name}`);
        return;
      }

      const jumpBtn = target.closest('[data-jump]');
      if (jumpBtn instanceof HTMLElement) {
        stopPlayback();
        currentTime = Number(jumpBtn.dataset.jump);
        if (scrubber) scrubber.value = String(currentTime);
        updateDeskView();
        announce(`Jumped to ${currentTime.toFixed(1)}s`);
      }
    });
  }

  if (restoreBtn) {
    restoreBtn.addEventListener('click', () => {
      nextClipNumber = 3;
      clips = initialClips.map((c) => ({ ...c }));
      renderClipList();
      announce('Sample clips restored');
    });
  }

  // Keyboard shortcut 'C' for the interactive illustration when not typing or using modifiers
  window.addEventListener('keydown', (e) => {
    if (e.ctrlKey || e.metaKey || e.altKey || e.repeat) return;
    const t = e.target;
    if (
      t instanceof HTMLInputElement ||
      t instanceof HTMLTextAreaElement ||
      t instanceof HTMLSelectElement ||
      (t instanceof HTMLElement && t.isContentEditable)
    ) {
      return;
    }
    if (e.key === 'c' || e.key === 'C') {
      if (!desk) return;
      const rect = desk.getBoundingClientRect();
      const inView = rect.bottom > 80 && rect.top < window.innerHeight;
      if (inView) {
        e.preventDefault();
        triggerSaveClip();
      }
    }
  });

  renderClipList();
  updateDeskView();

  // --- 2. Accessible WAI-ARIA Install Tabs (#install) ---
  const tabs = Array.from(document.querySelectorAll('.install-tab[role="tab"]'));
  const panels = Array.from(document.querySelectorAll('.install-panel[role="tabpanel"]'));

  function activateTab(nextTab, moveFocus = false) {
    tabs.forEach((tab) => {
      const selected = tab === nextTab;
      tab.setAttribute('aria-selected', selected ? 'true' : 'false');
      tab.tabIndex = selected ? 0 : -1;
    });
    panels.forEach((panel) => {
      panel.hidden = panel.id !== nextTab.dataset.tabTarget;
    });
    if (moveFocus) nextTab.focus();
  }

  if (tabs.length > 0 && panels.length > 0) {
    // Preserve installation bookmarks from the previous site. The canonical
    // #tab-* targets are visible panel titles so they work without JavaScript.
    function tabFromHash() {
      let id = '';
      try {
        id = decodeURIComponent(window.location.hash.slice(1));
      } catch {
        return null;
      }
      if (!id) return null;
      const direct = tabs.find((tab) => tab.dataset.tabHash === id || tab.id === id);
      if (direct) return direct;
      const hashTarget = document.getElementById(id);
      const hashPanel = hashTarget?.closest('.install-panel');
      return hashPanel
        ? tabs.find((tab) => tab.dataset.tabTarget === hashPanel.id) || null
        : null;
    }

    function selectFromHash(initial = false) {
      const linked = tabFromHash();
      if (linked || initial) activateTab(linked || tabs[0], false);
      if (linked) {
        const target = document.getElementById(linked.dataset.tabHash || linked.dataset.tabTarget);
        target?.scrollIntoView();
      }
    }
    selectFromHash(true);
    window.addEventListener('hashchange', () => selectFromHash());
    tabs.forEach((tab, index) => {
      tab.addEventListener('click', () => activateTab(tab, false));
      tab.addEventListener('keydown', (e) => {
        let nextIndex = null;
        if (e.key === 'ArrowRight') nextIndex = (index + 1) % tabs.length;
        else if (e.key === 'ArrowLeft') nextIndex = (index - 1 + tabs.length) % tabs.length;
        else if (e.key === 'Home') nextIndex = 0;
        else if (e.key === 'End') nextIndex = tabs.length - 1;
        if (nextIndex !== null) {
          e.preventDefault();
          activateTab(tabs[nextIndex], true);
        }
      });
    });
  }

  // --- 3. Copy Commands Buttons ---
  document.querySelectorAll('[data-copy-from]').forEach((btn) => {
    btn.addEventListener('click', async () => {
      const id = btn.getAttribute('data-copy-from');
      const codeEl = id ? document.getElementById(id) : null;
      if (!codeEl || !navigator.clipboard) return;
      const original = btn.textContent;
      try {
        await navigator.clipboard.writeText(codeEl.textContent || '');
        btn.textContent = 'Copied';
        setTimeout(() => {
          btn.textContent = original;
        }, 1800);
      } catch {
        btn.textContent = 'Select manually';
        setTimeout(() => {
          btn.textContent = original;
        }, 1800);
      }
    });
  });
})();
