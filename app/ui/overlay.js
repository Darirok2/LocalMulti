(() => {
  "use strict";

  const PRESETS = {
    "1A_electric_cobalt": { bg: "#0B0E14", surface: "#131822", border: "#232D42", text: "#E6EAF0", accent: "#3B82F6", ok: "#22C55E" },
    "1B_cyber_cyan": { bg: "#0A0F12", surface: "#111A20", border: "#20333E", text: "#E2F1F5", accent: "#06B6D4", ok: "#10B981" },
    "1C_signal_amber": { bg: "#0E0D0C", surface: "#181614", border: "#352F26", text: "#F2EFEA", accent: "#F59E0B", ok: "#22C55E" },
  };
  const SVG_NS = "http://www.w3.org/2000/svg";
  const LAYOUT_STORAGE_KEY = "lm_overlay_layout_v2";
  const WIN_IDS = ["lobby", "chat", "achievements", "mods", "notes"];
  const MIN_WIN_W = 280;
  const MIN_WIN_H = 240;

  const tauriCore = window.__TAURI__?.core || null;
  const tauriEvent = window.__TAURI__?.event || null;
  const invoke = tauriCore ? tauriCore.invoke : null;
  const listen = tauriEvent ? tauriEvent.listen : null;

  const el = {
    pinnedNoteWidget: document.getElementById("pinnedNoteWidget"),
    pinnedNoteTitle: document.getElementById("pinnedNoteTitle"),
    pinnedNoteBody: document.getElementById("pinnedNoteBody"),
    toastStack: document.getElementById("toastStack"),
    interactiveLayer: document.getElementById("interactiveLayer"),
    gameTitle: document.getElementById("ovGameTitle"),
    sessionTimer: document.getElementById("ovSessionTimer"),
    clock: document.getElementById("ovClock"),
    tunnelBadge: document.getElementById("ovTunnelBadge"),
    hotkeyHint: document.getElementById("ovHotkeyHint"),
    statusBanner: document.getElementById("ovStatusBanner"),
    ctxMenu: document.getElementById("ovCtxMenu"),

    wins: {
      lobby: document.getElementById("winLobby"),
      chat: document.getElementById("winChat"),
      achievements: document.getElementById("winAch"),
      mods: document.getElementById("winMods"),
      notes: document.getElementById("winNotes"),
    },
    dockBtns: {
      lobby: document.getElementById("dockLobbyBtn"),
      chat: document.getElementById("dockChatBtn"),
      achievements: document.getElementById("dockAchBtn"),
      mods: document.getElementById("dockModsBtn"),
      notes: document.getElementById("dockNotesBtn"),
    },

    lobbyBadge: document.getElementById("ovLobbyBadge"),
    roomName: document.getElementById("ovRoomName"),
    roomSub: document.getElementById("ovRoomSub"),
    copyLinkBtn: document.getElementById("ovCopyLinkBtn"),
    copyCodeBtn: document.getElementById("ovCopyCodeBtn"),
    joinLobbyBtn: document.getElementById("ovJoinLobbyBtn"),
    peersCount: document.getElementById("ovPeersCount"),
    peersList: document.getElementById("ovPeersList"),
    openModsQuickBtn: document.getElementById("ovOpenModsQuickBtn"),
    openAchQuickBtn: document.getElementById("ovOpenAchQuickBtn"),
    modsBadge: document.getElementById("ovModsBadge"),
    modsSummary: document.getElementById("ovModsSummary"),
    leftAchCount: document.getElementById("ovLeftAchCount"),
    leftAchFill: document.getElementById("ovLeftAchFill"),
    leftAchLatest: document.getElementById("ovLeftAchLatest"),
    leftAchIcon: document.getElementById("ovLeftAchIcon"),
    leftAchTitle: document.getElementById("ovLeftAchTitle"),
    leftAchDate: document.getElementById("ovLeftAchDate"),

    modsHeadBadge: document.getElementById("ovModsHeadBadge"),
    modProfileVanilla: document.getElementById("ovModProfileVanilla"),
    modProfileCoop: document.getElementById("ovModProfileCoop"),
    modsCompatText: document.getElementById("ovModsCompatText"),
    modsFilesCount: document.getElementById("ovModsFilesCount"),
    modsList: document.getElementById("ovModsList"),
    modsShareCfgBtn: document.getElementById("ovModsShareCfgBtn"),
    modsCopyThemeBtn: document.getElementById("ovModsCopyThemeBtn"),

    chatBadge: document.getElementById("ovChatBadge"),
    chatPeersStrip: document.getElementById("ovChatPeersStrip"),
    chatMessages: document.getElementById("ovChatMessages"),
    chatPinnedHint: document.getElementById("ovChatPinnedHint"),
    chatForm: document.getElementById("ovChatForm"),
    chatInput: document.getElementById("ovChatInput"),

    achHeadCount: document.getElementById("ovAchHeadCount"),
    achSummaryTitle: document.getElementById("ovAchSummaryTitle"),
    achSummaryPct: document.getElementById("ovAchSummaryPct"),
    achProgressFill: document.getElementById("ovAchProgressFill"),
    achList: document.getElementById("ovAchList"),
    filterBtns: Array.from(document.querySelectorAll(".ach-filter")),

    notesTabs: document.getElementById("ovNotesTabs"),
    noteSaveBadge: document.getElementById("ovNoteSaveBadge"),
    noteTitleInput: document.getElementById("ovNoteTitleInput"),
    noteContentInput: document.getElementById("ovNoteContentInput"),
    notePinCheck: document.getElementById("ovNotePinCheck"),
    noteDeleteBtn: document.getElementById("ovNoteDeleteBtn"),
    noteOpacityVal: document.getElementById("ovNoteOpacityVal"),
    noteOpacitySlider: document.getElementById("ovNoteOpacitySlider"),

    dockResetBtn: document.getElementById("dockResetBtn"),
    dockLauncherBtn: document.getElementById("dockLauncherBtn"),
    dockCloseBtn: document.getElementById("dockCloseBtn"),
  };

  let appState = null;
  let tunnelStatus = null;
  let overlayState = null;
  let uiSettings = null;
  let achSnapshot = { totalCount: 0, unlockedCount: 0, items: [] };
  let achFilter = "all";
  let notes = [];
  let activeNoteId = "";
  let noteSaveTimer = null;
  let statusTimer = null;
  let isPreviewMode = false;

  let topZ = 50;
  let focusedWin = "lobby";
  let winState = {};
  let dragState = null;

  function defaultLayout() {
    const vw = Math.max(960, window.innerWidth || 1280);
    const vh = Math.max(600, window.innerHeight || 720);
    const sideTop = vw >= 1120 ? 18 : 62;
    const maxH = Math.max(MIN_WIN_H, vh - 96);
    const stdH = Math.min(600, maxH);
    return {
      lobby: { open: true, x: 18, y: sideTop, w: 320, h: stdH, z: 42 },
      chat: { open: true, x: Math.max(18, vw - 386), y: sideTop, w: 368, h: stdH, z: 41 },
      achievements: { open: false, x: Math.round((vw - 418) / 2), y: 78, w: 418, h: Math.min(520, maxH), z: 40 },
      mods: { open: false, x: 76, y: 86, w: 356, h: Math.min(504, maxH), z: 39 },
      notes: { open: false, x: Math.max(40, vw - 448), y: 92, w: 368, h: Math.min(470, maxH), z: 38 },
    };
  }

  function clampWinRect(rect) {
    const vw = Math.max(640, window.innerWidth || 1280);
    const vh = Math.max(480, window.innerHeight || 720);
    const w = Math.max(MIN_WIN_W, Math.min(Math.round(rect.w || 320), vw));
    const h = Math.max(MIN_WIN_H, Math.min(Math.round(rect.h || 420), vh));
    const x = Math.max(0, Math.min(Math.round(rect.x ?? 18), vw - w));
    const y = Math.max(0, Math.min(Math.round(rect.y ?? 18), vh - h));
    return { x, y, w, h };
  }

  function loadLayout() {
    const def = defaultLayout();
    if (isPreviewMode) return def;
    try {
      const raw = localStorage.getItem(LAYOUT_STORAGE_KEY);
      if (!raw) return def;
      const parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object") return def;
      for (const id of WIN_IDS) {
        if (parsed[id] && typeof parsed[id] === "object") {
          const clamped = clampWinRect(parsed[id]);
          def[id] = {
            open: Boolean(parsed[id].open),
            x: clamped.x,
            y: clamped.y,
            w: clamped.w,
            h: clamped.h,
            z: typeof parsed[id].z === "number" ? parsed[id].z : def[id].z,
          };
        }
      }
    } catch {}
    return def;
  }

  function saveLayout() {
    if (isPreviewMode) return;
    try {
      localStorage.setItem(LAYOUT_STORAGE_KEY, JSON.stringify(winState));
    } catch {}
  }

  function normalizeZIndices() {
    const ordered = WIN_IDS.slice().sort((a, b) => (winState[a].z || 0) - (winState[b].z || 0));
    let z = 40;
    for (const id of ordered) {
      winState[id].z = z++;
    }
    topZ = z;
  }

  function pickTopOpenWindow() {
    let best = "";
    let bestZ = -1;
    for (const id of WIN_IDS) {
      if (winState[id]?.open && (winState[id].z || 0) > bestZ) {
        bestZ = winState[id].z || 0;
        best = id;
      }
    }
    return best;
  }

  function applyWindowsDom() {
    for (const id of WIN_IDS) {
      const node = el.wins[id];
      const st = winState[id];
      if (!node || !st) continue;
      const c = clampWinRect(st);
      st.x = c.x;
      st.y = c.y;
      st.w = c.w;
      st.h = c.h;
      node.style.left = `${st.x}px`;
      node.style.top = `${st.y}px`;
      node.style.width = `${st.w}px`;
      node.style.height = `${st.h}px`;
      node.style.zIndex = String(st.z || 40);
      node.classList.toggle("hidden", !st.open);
      node.classList.toggle("is-focused", st.open && id === focusedWin);

      const dBtn = el.dockBtns[id];
      if (dBtn) {
        dBtn.classList.toggle("is-open", st.open);
        dBtn.classList.toggle("active", st.open && id === focusedWin);
      }
    }
    if (el.chatPeersStrip) {
      el.chatPeersStrip.classList.toggle("hidden", Boolean(winState.lobby?.open));
    }
  }

  function bringToFront(winId) {
    if (!winState[winId]) return;
    if (topZ > 800) normalizeZIndices();
    topZ += 1;
    winState[winId].z = topZ;
    focusedWin = winId;
    applyWindowsDom();
    saveLayout();
  }

  function openWindow(winId) {
    if (!winState[winId]) return;
    winState[winId].open = true;
    bringToFront(winId);
    if (winId === "achievements") refreshAchievements();
    if (winId === "notes") refreshNotes();
  }

  function closeWindow(winId) {
    if (!winState[winId]) return;
    winState[winId].open = false;
    if (focusedWin === winId) {
      focusedWin = pickTopOpenWindow();
    }
    applyWindowsDom();
    saveLayout();
  }

  function toggleWindowFromDock(winId) {
    const st = winState[winId];
    if (!st) return;
    if (!st.open) {
      openWindow(winId);
    } else if (focusedWin !== winId) {
      bringToFront(winId);
    } else {
      closeWindow(winId);
    }
  }

  function resetLayout() {
    winState = defaultLayout();
    normalizeZIndices();
    focusedWin = "lobby";
    applyWindowsDom();
    saveLayout();
    showStatus("Раскладка окон сброшена", false);
  }

  function isEditableTarget(target) {
    if (!(target instanceof HTMLElement)) return false;
    if (target.disabled || target.readOnly) return false;
    const tag = target.tagName;
    if (tag === "TEXTAREA") return true;
    if (tag !== "INPUT") return false;
    const t = (target.type || "text").toLowerCase();
    return ["text", "search", "url", "email", "password", "number"].includes(t);
  }

  function closeCtxMenu() {
    if (!el.ctxMenu) return;
    el.ctxMenu.classList.add("hidden");
    while (el.ctxMenu.firstChild) el.ctxMenu.removeChild(el.ctxMenu.firstChild);
  }

  function showCtxMenu(x, y, headerText, items) {
    if (!el.ctxMenu) return;
    closeCtxMenu();
    if (headerText) {
      const hdr = document.createElement("div");
      hdr.className = "ov-ctx-header";
      hdr.textContent = headerText;
      el.ctxMenu.appendChild(hdr);
    }
    for (const item of items) {
      if (item.sep) {
        const sep = document.createElement("div");
        sep.className = "ov-ctx-sep";
        el.ctxMenu.appendChild(sep);
        continue;
      }
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "ov-ctx-item" + (item.primary ? " is-primary" : "");
      btn.textContent = item.label;
      btn.disabled = Boolean(item.disabled);
      btn.addEventListener("click", async () => {
        closeCtxMenu();
        if (typeof item.onClick === "function") {
          await item.onClick();
        }
      });
      el.ctxMenu.appendChild(btn);
    }
    el.ctxMenu.classList.remove("hidden");
    const rect = el.ctxMenu.getBoundingClientRect();
    const nx = Math.max(8, Math.min(x, (window.innerWidth || 1280) - rect.width - 8));
    const ny = Math.max(8, Math.min(y, (window.innerHeight || 720) - rect.height - 8));
    el.ctxMenu.style.left = `${nx}px`;
    el.ctxMenu.style.top = `${ny}px`;
  }

  function openEditableContextMenu(target, x, y) {
    const readOnly = Boolean(target.readOnly || target.disabled);
    const hasSel = (target.selectionEnd || 0) > (target.selectionStart || 0);
    showCtxMenu(x, y, null, [
      {
        label: "Вырезать",
        disabled: readOnly || !hasSel,
        onClick: async () => {
          const start = target.selectionStart || 0;
          const end = target.selectionEnd || 0;
          const sel = target.value.slice(start, end);
          if (!sel) return;
          if (invoke) {
            try { await invoke("write_clipboard_text", { text: sel }); } catch {}
          }
          target.setRangeText("", start, end, "start");
          target.dispatchEvent(new Event("input", { bubbles: true }));
          target.focus();
        },
      },
      {
        label: "Копировать",
        disabled: !hasSel,
        onClick: async () => {
          const sel = target.value.slice(target.selectionStart || 0, target.selectionEnd || 0);
          if (!sel) return;
          if (invoke) {
            try { await invoke("write_clipboard_text", { text: sel }); } catch {}
          }
          target.focus();
        },
      },
      {
        label: "Вставить",
        disabled: readOnly,
        onClick: async () => {
          if (invoke) {
            try {
              const txt = await invoke("read_clipboard_text");
              if (typeof txt === "string" && txt.length > 0) {
                const start = target.selectionStart ?? target.value.length;
                const end = target.selectionEnd ?? target.value.length;
                target.setRangeText(txt, start, end, "end");
                target.dispatchEvent(new Event("input", { bubbles: true }));
              }
            } catch {}
          }
          target.focus();
        },
      },
      { sep: true },
      {
        label: "Выделить всё",
        onClick: () => {
          target.focus();
          if (typeof target.select === "function") target.select();
        },
      },
    ]);
  }

  function openPeerContextMenu(peer, x, y) {
    const sess = appState?.session;
    const myName = appState?.playerName || "";
    const isSelf = Boolean(myName && peer.playerName === myName);
    const role = peer.isHost ? "Хост" : "Участник";
    const ping = typeof peer.pingMs === "number" ? ` · ${peer.pingMs} мс` : "";
    const gameName = overlayState?.attachedGameName || sess?.gameName || "игра";
    const inviteCode = uiSettings?.lastSession?.inviteCode || "";
    const items = [];

    if (!isSelf) {
      items.push({
        label: "Пригласить в лобби",
        primary: true,
        onClick: async () => {
          const lobbyTag = sess?.gameLobbyId ? ` [lobby:${sess.gameLobbyId}]` : "";
          const text = `@${peer.playerName} Приглашаю в лобби «${gameName}»${lobbyTag}`;
          if (!invoke) {
            showStatus(`Приглашение отправлено игроку ${peer.playerName}`, false);
            return;
          }
          try {
            appState = await invoke("send_chat_message", { text, kind: "invite" });
            renderLobbyAndMods();
            showStatus(`Приглашение отправлено игроку ${peer.playerName}`, false);
          } catch (err) {
            showStatus(String(err), true);
          }
        },
      });
    }

    if (peer.isHost && sess?.status === "joined" && sess?.gameLobbyId) {
      items.push({
        label: "▶ Присоединиться к лобби",
        primary: true,
        onClick: async () => {
          const gid = activeGameId();
          if (!invoke || !gid) return;
          try {
            await invoke("join_running_game_lobby", { gameId: gid, lobbyId: sess.gameLobbyId });
            showStatus("Команда входа в лобби отправлена игре", false);
          } catch (err) {
            showStatus(String(err), true);
          }
        },
      });
    }

    items.push({
      label: "Написать в чат",
      onClick: () => {
        openWindow("chat");
        el.chatInput.value = `@${peer.playerName} `;
        el.chatInput.focus();
      },
    });

    items.push({
      label: "Отправить конфиг",
      onClick: () => sendConfigMessage(peer.playerName),
    });

    items.push({ sep: true });
    items.push({
      label: "Копировать ссылку приглашения",
      disabled: !inviteCode && !isPreviewMode,
      onClick: () => copyRoomInvite(true),
    });
    items.push({
      label: "Копировать код LM-…",
      disabled: !inviteCode && !isPreviewMode,
      onClick: () => copyRoomInvite(false),
    });

    showCtxMenu(x, y, `${peer.playerName} · ${role}${ping}`, items);
  }

  function svgEl(tag, attrs) {
    const node = document.createElementNS(SVG_NS, tag);
    for (const [k, v] of Object.entries(attrs || {})) {
      node.setAttribute(k, String(v));
    }
    return node;
  }

  function buildSteamFallbackIcon(kind, unlocked) {
    const svg = svgEl("svg", { viewBox: "0 0 64 64" });
    const bg = unlocked
      ? (kind === "team" ? "#123a5c" : kind === "signal" ? "#0f3246" : "#16382b")
      : "#19202e";
    svg.appendChild(svgEl("rect", { width: 64, height: 64, fill: bg }));
    if (kind === "hidden" && !unlocked) {
      svg.appendChild(svgEl("circle", { cx: 32, cy: 32, r: 18, fill: "#232d42" }));
      const txt = svgEl("text", {
        x: 32,
        y: 41,
        "text-anchor": "middle",
        fill: "#6e7e98",
        "font-family": "Bahnschrift,Segoe UI,sans-serif",
        "font-size": 26,
        "font-weight": 600,
      });
      txt.textContent = "?";
      svg.appendChild(txt);
      return svg;
    }
    if (kind === "team") {
      svg.appendChild(svgEl("circle", { cx: 24, cy: 24, r: 7, fill: "#38bdf8" }));
      svg.appendChild(svgEl("circle", { cx: 40, cy: 24, r: 7, fill: "#22c55e" }));
      svg.appendChild(svgEl("path", { d: "M12 46c0-7 5-12 12-12s12 5 12 12", fill: "#0ea5e9" }));
      svg.appendChild(svgEl("path", { d: "M28 46c0-7 5-12 12-12s12 5 12 12", fill: "#16a34a" }));
      svg.appendChild(svgEl("path", { d: "M28 24h8", stroke: "#e6eaf0", "stroke-width": 3, fill: "none" }));
      return svg;
    }
    if (kind === "signal") {
      svg.appendChild(svgEl("circle", { cx: 32, cy: 36, r: 5, fill: "#22d3ee" }));
      svg.appendChild(svgEl("path", { d: "M21 29a14 14 0 0 1 22 0M14 22a24 24 0 0 1 36 0", stroke: "#38bdf8", "stroke-width": 4, fill: "none", "stroke-linecap": "round" }));
      svg.appendChild(svgEl("rect", { x: 29, y: 40, width: 6, height: 14, rx: 2, fill: "#06b6d4" }));
      return svg;
    }
    if (kind === "bolt") {
      svg.appendChild(svgEl("polygon", { points: "35,10 17,36 30,36 28,54 47,28 34,28", fill: unlocked ? "#facc15" : "#64748b" }));
      return svg;
    }
    svg.appendChild(svgEl("circle", { cx: 32, cy: 30, r: 19, fill: unlocked ? "#22c55e" : "#334155", opacity: "0.24" }));
    svg.appendChild(svgEl("path", { d: "M21 18h22v12a11 11 0 0 1-22 0V18z", fill: unlocked ? "#facc15" : "#64748b" }));
    svg.appendChild(svgEl("rect", { x: 29, y: 40, width: 6, height: 8, fill: unlocked ? "#eab308" : "#475569" }));
    svg.appendChild(svgEl("rect", { x: 20, y: 48, width: 24, height: 5, rx: 2, fill: unlocked ? "#ca8a04" : "#334155" }));
    return svg;
  }

  function pickIconKind(item) {
    const key = (item.apiName || item.displayName || "").toLowerCase();
    if (item.hidden && !item.unlocked) return "hidden";
    if (key.includes("team") || key.includes("coop") || key.includes("команд")) return "team";
    if (key.includes("signal") || key.includes("net") || key.includes("сигнал")) return "signal";
    if (key.includes("eng") || key.includes("bolt") || key.includes("инженер")) return "bolt";
    return "trophy";
  }

  function formatEarnedDate(epochSec) {
    if (!epochSec || epochSec <= 0) return "Открыто";
    try {
      const d = new Date(epochSec * 1000);
      const hh = String(d.getHours()).padStart(2, "0");
      const mm = String(d.getMinutes()).padStart(2, "0");
      const dd = String(d.getDate()).padStart(2, "0");
      const mo = String(d.getMonth() + 1).padStart(2, "0");
      return `Открыто ${dd}.${mo}, ${hh}:${mm}`;
    } catch {
      return "Открыто";
    }
  }

  function activeGameId() {
    return overlayState?.attachedGameId || appState?.session?.gameId || "";
  }

  function currentGameProfile() {
    const gid = activeGameId();
    if (!gid || !appState?.games) return null;
    return appState.games.find((g) => g.id === gid) || null;
  }

  function applyTheme(settings) {
    if (!settings) return;
    const pal = settings.themePreset === "custom"
      ? (settings.customPalette || PRESETS["1A_electric_cobalt"])
      : (PRESETS[settings.themePreset] || PRESETS["1A_electric_cobalt"]);
    const root = document.documentElement.style;
    root.setProperty("--bg", pal.bg);
    root.setProperty("--surface", pal.surface);
    root.setProperty("--border", pal.border);
    root.setProperty("--text", pal.text);
    root.setProperty("--accent", pal.accent);
    root.setProperty("--ok", pal.ok);
    if (el.toastStack && settings.overlayToastCorner) {
      el.toastStack.setAttribute("data-corner", settings.overlayToastCorner);
    }
    if (el.hotkeyHint) {
      el.hotkeyHint.textContent = settings.overlayHotkey === "alt_l" ? "Alt+L" : "Esc";
    }
  }

  function showStatus(msg, isErr) {
    if (statusTimer) clearTimeout(statusTimer);
    el.statusBanner.textContent = msg || "";
    el.statusBanner.classList.toggle("hidden", !msg);
    el.statusBanner.classList.toggle("err", Boolean(isErr));
    if (msg) {
      statusTimer = setTimeout(() => el.statusBanner.classList.add("hidden"), 4000);
    }
  }

  function updateClockAndTimer() {
    const now = new Date();
    el.clock.textContent = `${String(now.getHours()).padStart(2, "0")}:${String(now.getMinutes()).padStart(2, "0")}`;
    const since = overlayState?.attachedSinceEpochMs;
    if (typeof since === "number" && since > 0) {
      const totalMins = Math.max(0, Math.floor((Date.now() - since) / 60000));
      const hh = String(Math.floor(totalMins / 60)).padStart(2, "0");
      const mm = String(totalMins % 60).padStart(2, "0");
      el.sessionTimer.textContent = `Сессия ${hh}:${mm}`;
    } else if (isPreviewMode) {
      el.clock.textContent = "14:15";
      el.sessionTimer.textContent = "Сессия 01:24";
    }
  }

  function renderPinnedNoteWidget() {
    const pinned = notes.find((n) => n.pinned);
    if (!pinned) {
      el.pinnedNoteWidget.classList.add("hidden");
      el.chatPinnedHint.classList.add("hidden");
      return;
    }
    el.pinnedNoteTitle.textContent = pinned.title || "Заметка";
    el.pinnedNoteBody.textContent = pinned.content || "";
    const op = Math.max(0.35, Math.min(1, (pinned.opacity || 75) / 100));
    el.pinnedNoteWidget.style.background = `rgba(11, 14, 20, ${op.toFixed(2)})`;
    el.pinnedNoteWidget.classList.toggle("hidden", !el.interactiveLayer.classList.contains("hidden"));

    const firstLine = (pinned.content || "").split(/\r?\n/).find((s) => s.trim()) || "";
    el.chatPinnedHint.textContent = `Закреплено · ${pinned.title}${firstLine ? ": " + firstLine : ""}`;
    el.chatPinnedHint.classList.remove("hidden");
  }

  function renderToast(payload) {
    const card = document.createElement("div");
    const isAch = payload.kind === "achievement" || payload.kind === "achievement_progress";
    const isInvite = payload.kind === "invite";
    card.className = "ov-toast " + (isAch ? "ov-toast-achievement" : (isInvite ? "ov-toast-invite" : "ov-toast-info"));

    const icon = document.createElement("div");
    icon.className = "ov-toast-icon";
    if (payload.iconDataUrl) {
      const img = document.createElement("img");
      img.src = payload.iconDataUrl;
      img.alt = "";
      icon.appendChild(img);
    } else if (isAch) {
      icon.appendChild(buildSteamFallbackIcon("team", true));
    } else if (isInvite) {
      icon.textContent = "▶";
    } else {
      icon.textContent = "●";
    }

    const body = document.createElement("div");
    body.className = "ov-toast-body";
    if (isAch) {
      const kicker = document.createElement("div");
      kicker.className = "ov-toast-kicker";
      kicker.textContent = payload.kind === "achievement" ? "Достижение разблокировано" : "Прогресс достижения";
      body.appendChild(kicker);
    } else if (isInvite) {
      const kicker = document.createElement("div");
      kicker.className = "ov-toast-kicker";
      kicker.textContent = "Приглашение в лобби";
      body.appendChild(kicker);
    }
    const title = document.createElement("div");
    title.className = "ov-toast-title";
    title.textContent = (payload.title || "LocalMulti").replace(/^Достижение:\s*/i, "");
    body.appendChild(title);

    if (payload.body) {
      const desc = document.createElement("div");
      desc.className = "ov-toast-desc";
      desc.textContent = payload.body;
      body.appendChild(desc);
    }
    if (typeof payload.progressMax === "number" && payload.progressMax > 0) {
      const pct = Math.min(100, Math.round(((payload.progressCur || 0) / payload.progressMax) * 100));
      const track = document.createElement("div");
      track.className = "ov-toast-progress";
      const bar = document.createElement("div");
      bar.className = "ov-toast-progress-bar";
      bar.style.width = `${pct}%`;
      track.appendChild(bar);
      body.appendChild(track);
    }

    card.appendChild(icon);
    card.appendChild(body);
    el.toastStack.appendChild(card);

    if (!isPreviewMode) {
      setTimeout(() => {
        if (card.parentNode) card.parentNode.removeChild(card);
      }, 4800);
    }
  }

  function renderLobbyAndMods() {
    const sess = appState?.session;
    const game = currentGameProfile();
    el.gameTitle.textContent = overlayState?.attachedGameName || game?.inspection?.gameName || sess?.gameName || "LocalMulti";

    if (tunnelStatus?.provider === "iroh" && tunnelStatus.activeMode) {
      const kind = tunnelStatus.connectionKind === "direct_p2p" ? "P2P" : "Relay";
      const rtt = typeof tunnelStatus.rttMs === "number" ? ` · ${tunnelStatus.rttMs} мс` : "";
      el.tunnelBadge.textContent = `iroh ${kind}${rtt}`;
    } else if (sess?.status === "hosting" || sess?.status === "joined") {
      el.tunnelBadge.textContent = "LAN / VPN";
    } else {
      el.tunnelBadge.textContent = "Ожидание";
    }

    const active = sess && (sess.status === "hosting" || sess.status === "joined");
    const peers = sess?.peers || [];
    el.peersCount.textContent = active ? `${peers.length} / ${sess.maxPlayers || 4}` : "0";
    if (active) {
      el.lobbyBadge.textContent = `${sess.status === "hosting" ? "Хост" : "Участник"} · ${peers.length}/${sess.maxPlayers || 4}`;
      el.chatBadge.textContent = sess.roomName || "Комната";
    } else {
      el.lobbyBadge.textContent = "Ожидание";
      el.chatBadge.textContent = "Лобби";
    }

    if (active) {
      el.roomName.textContent = sess.roomName || "Локальная комната";
      el.roomSub.textContent = sess.gameLobbyId
        ? `ID лобби: ${sess.gameLobbyId}`
        : (sess.status === "hosting" ? "Создайте лобби внутри игры" : "Ожидание лобби хоста");
      el.joinLobbyBtn.classList.toggle("hidden", !(sess.status === "joined" && sess.gameLobbyId));
    } else {
      el.roomName.textContent = "Нет активной комнаты";
      el.roomSub.textContent = "Создайте комнату в лаунчере или войдите по LM-…";
      el.joinLobbyBtn.classList.add("hidden");
    }

    while (el.peersList.firstChild) el.peersList.removeChild(el.peersList.firstChild);
    while (el.chatPeersStrip.firstChild) el.chatPeersStrip.removeChild(el.chatPeersStrip.firstChild);
    if (peers.length === 0) {
      const empty = document.createElement("div");
      empty.className = "muted";
      empty.textContent = "Пока нет подключённых участников";
      el.peersList.appendChild(empty);
    } else {
      for (const p of peers) {
        const row = document.createElement("div");
        row.className = "peer-row";
        row.title = "ПКМ — меню игрока";
        const name = document.createElement("span");
        name.className = "peer-name";
        const dot = document.createElement("span");
        dot.className = "dot-ok";
        name.appendChild(dot);
        const readyMark = p.preflight?.ready ? " ✓" : "";
        name.appendChild(document.createTextNode(p.playerName + (p.isHost ? " (Хост)" : "") + readyMark));

        const right = document.createElement("span");
        right.className = "peer-right";
        const ping = document.createElement("span");
        ping.className = "muted mono";
        ping.textContent = typeof p.pingMs === "number" ? `${p.pingMs} мс` : "—";
        const more = document.createElement("button");
        more.type = "button";
        more.className = "peer-more-btn";
        more.textContent = "⋮";
        more.title = "Действия с игроком";
        more.addEventListener("click", (ev) => {
          ev.stopPropagation();
          const r = more.getBoundingClientRect();
          openPeerContextMenu(p, r.left, r.bottom + 4);
        });
        right.appendChild(ping);
        right.appendChild(more);
        row.appendChild(name);
        row.appendChild(right);
        row.addEventListener("contextmenu", (ev) => {
          ev.preventDefault();
          ev.stopPropagation();
          openPeerContextMenu(p, ev.clientX, ev.clientY);
        });
        el.peersList.appendChild(row);

        const chip = document.createElement("span");
        chip.className = "peer-chip";
        const cdot = document.createElement("span");
        cdot.className = "dot-ok";
        chip.appendChild(cdot);
        chip.appendChild(document.createTextNode(p.playerName + (p.isHost ? " (Хост)" : "")));
        if (typeof p.pingMs === "number") {
          const cp = document.createElement("span");
          cp.className = "muted mono";
          cp.textContent = `${p.pingMs} мс`;
          chip.appendChild(cp);
        }
        chip.addEventListener("contextmenu", (ev) => {
          ev.preventDefault();
          ev.stopPropagation();
          openPeerContextMenu(p, ev.clientX, ev.clientY);
        });
        el.chatPeersStrip.appendChild(chip);
      }
    }

    // Mods
    const mods = game?.inspection?.modManifest?.mods || [];
    const profile = uiSettings?.modProfiles?.[activeGameId()] || "coop";
    el.modsBadge.textContent = profile === "vanilla" ? "Ванилла" : `Кооп · ${mods.length}`;
    el.modProfileCoop.textContent = `Кооп · ${mods.length}`;
    el.modProfileVanilla.classList.toggle("btn-primary", profile === "vanilla");
    el.modProfileCoop.classList.toggle("btn-primary", profile !== "vanilla");
    el.modsFilesCount.textContent = `${mods.length} файлов`;
    const compatOk = !(sess?.modDiff && !sess.modDiff.isCompatible);
    el.modsHeadBadge.textContent = compatOk ? "SHA OK" : "Отличия";
    el.modsSummary.textContent = !compatOk
      ? "Есть отличия модов от хоста"
      : (mods.length > 0 ? "Сборки совпадают · SHA OK" : "Чистая сборка · Zero-Overwrite");
    el.modsCompatText.textContent = el.modsSummary.textContent;

    while (el.modsList.firstChild) el.modsList.removeChild(el.modsList.firstChild);
    if (mods.length === 0) {
      const empty = document.createElement("div");
      empty.className = "muted";
      empty.textContent = "Модов пока нет (ванильный запуск).";
      el.modsList.appendChild(empty);
    } else {
      for (const m of mods) {
        const card = document.createElement("div");
        card.className = "mod-item";
        const top = document.createElement("div");
        top.className = "row-between";
        const mn = document.createElement("span");
        mn.className = "mod-name mono";
        mn.textContent = m.name || m.relativePath;
        const badge = document.createElement("span");
        badge.className = "badge " + (m.source === "localmulti" ? "badge-ok" : "");
        badge.textContent = m.source === "localmulti" ? "LocalMulti" : "Игра";
        top.appendChild(mn);
        top.appendChild(badge);
        const sub = document.createElement("span");
        sub.className = "muted mono";
        const kb = Math.max(1, Math.round((m.sizeBytes || 0) / 1024));
        sub.textContent = `${kb} KB · SHA256: ${(m.sha256 || "").slice(0, 10)}…`;
        card.appendChild(top);
        card.appendChild(sub);
        el.modsList.appendChild(card);
      }
    }

    // Chat messages
    const msgs = sess?.chatMessages || [];
    while (el.chatMessages.firstChild) el.chatMessages.removeChild(el.chatMessages.firstChild);
    if (msgs.length === 0) {
      const empty = document.createElement("div");
      empty.className = "muted";
      empty.textContent = "Сообщений пока нет — напишите другу прямо поверх игры.";
      el.chatMessages.appendChild(empty);
    } else {
      for (const m of msgs) {
        const row = document.createElement("div");
        row.className = "msg"
          + (m.kind === "config" ? " msg-cfg" : "")
          + (m.kind === "invite" ? " msg-invite" : "");
        const meta = document.createElement("div");
        meta.className = "msg-meta";
        const sender = document.createElement("span");
        sender.className = "msg-sender";
        const suffix = m.kind === "config" ? " · конфиг" : (m.kind === "invite" ? " · приглашение" : "");
        sender.textContent = m.senderName + suffix;
        const time = document.createElement("span");
        time.className = "mono";
        time.textContent = m.timestampDisplay || "";
        meta.appendChild(sender);
        meta.appendChild(time);
        const text = document.createElement("div");
        text.className = "msg-text";
        text.textContent = m.text;
        row.appendChild(meta);
        row.appendChild(text);

        if (m.kind === "invite") {
          const lobbyMatch = String(m.text || "").match(/\[lobby:([0-9]{4,24})\]/);
          const targetLobbyId = (lobbyMatch && lobbyMatch[1]) || sess?.gameLobbyId || "";
          if (targetLobbyId) {
            const actions = document.createElement("div");
            actions.className = "msg-actions";
            const joinBtn = document.createElement("button");
            joinBtn.type = "button";
            joinBtn.className = "btn btn-sm btn-ok";
            joinBtn.textContent = "▶ Принять и войти в лобби";
            joinBtn.addEventListener("click", async () => {
              const gid = activeGameId();
              if (!invoke || !gid) {
                showStatus("Команда входа в лобби отправлена игре", false);
                return;
              }
              try {
                await invoke("join_running_game_lobby", { gameId: gid, lobbyId: targetLobbyId });
                showStatus("Команда входа в лобби отправлена игре", false);
              } catch (err) {
                showStatus(String(err), true);
              }
            });
            actions.appendChild(joinBtn);
            row.appendChild(actions);
          }
        } else if (m.kind === "config") {
          const actions = document.createElement("div");
          actions.className = "msg-actions";
          const themeMatch = String(m.text || "").match(/LM-THEME:[0-9A-Fa-f-]{41}/);
          if (themeMatch && invoke) {
            const applyBtn = document.createElement("button");
            applyBtn.type = "button";
            applyBtn.className = "btn btn-sm btn-primary";
            applyBtn.textContent = "Применить тему";
            applyBtn.addEventListener("click", async () => {
              try {
                const pal = await invoke("decode_palette_code", { code: themeMatch[0] });
                const next = { ...uiSettings, themePreset: "custom", customPalette: pal };
                uiSettings = await invoke("save_ui_settings", { newSettings: next });
                applyTheme(uiSettings);
                showStatus("Тема друга применена", false);
              } catch (err) {
                showStatus(String(err), true);
              }
            });
            actions.appendChild(applyBtn);
          }
          const copyBtn = document.createElement("button");
          copyBtn.type = "button";
          copyBtn.className = "btn btn-sm";
          copyBtn.textContent = "Копировать";
          copyBtn.addEventListener("click", async () => {
            if (!invoke) return;
            await invoke("write_clipboard_text", { text: m.text });
            showStatus("Конфиг скопирован", false);
          });
          actions.appendChild(copyBtn);
          row.appendChild(actions);
        }
        el.chatMessages.appendChild(row);
      }
      el.chatMessages.scrollTop = el.chatMessages.scrollHeight;
    }
  }

  function renderAchievements() {
    const total = achSnapshot.totalCount || 0;
    const unlocked = achSnapshot.unlockedCount || 0;
    const pct = total > 0 ? Math.round((unlocked / total) * 100) : 0;

    el.achHeadCount.textContent = `${unlocked}/${total}`;
    el.leftAchCount.textContent = `${unlocked} / ${total} · ${pct}%`;
    el.leftAchFill.style.width = `${pct}%`;
    el.achSummaryTitle.textContent = total > 0 ? `Открыто ${unlocked} из ${total}` : "Достижения не найдены";
    el.achSummaryPct.textContent = `${pct}%`;
    el.achProgressFill.style.width = `${pct}%`;

    const latest = (achSnapshot.items || []).find((i) => i.unlocked);
    if (latest) {
      el.leftAchLatest.classList.remove("hidden");
      while (el.leftAchIcon.firstChild) el.leftAchIcon.removeChild(el.leftAchIcon.firstChild);
      if (latest.iconDataUrl) {
        const img = document.createElement("img");
        img.src = latest.iconDataUrl;
        img.alt = "";
        el.leftAchIcon.appendChild(img);
      } else {
        el.leftAchIcon.appendChild(buildSteamFallbackIcon(pickIconKind(latest), true));
      }
      el.leftAchTitle.textContent = latest.displayName;
      el.leftAchDate.textContent = formatEarnedDate(latest.earnedTime);
    } else {
      el.leftAchLatest.classList.add("hidden");
    }

    const filtered = (achSnapshot.items || []).filter((item) => {
      if (achFilter === "unlocked") return item.unlocked;
      if (achFilter === "locked") return !item.unlocked;
      return true;
    });

    while (el.achList.firstChild) el.achList.removeChild(el.achList.firstChild);
    if (filtered.length === 0) {
      const empty = document.createElement("div");
      empty.className = "muted";
      empty.textContent = "Нет достижений для выбранного фильтра.";
      el.achList.appendChild(empty);
      return;
    }

    for (const item of filtered) {
      const card = document.createElement("div");
      card.className = "ach-card " + (item.unlocked ? "unlocked" : "locked");

      const art = document.createElement("div");
      art.className = "ach-art";
      if (item.iconDataUrl) {
        const img = document.createElement("img");
        img.src = item.iconDataUrl;
        img.alt = "";
        art.appendChild(img);
      } else {
        art.appendChild(buildSteamFallbackIcon(pickIconKind(item), item.unlocked));
      }

      const body = document.createElement("div");
      body.className = "ach-body";
      const name = document.createElement("div");
      name.className = "ach-name";
      name.textContent = item.hidden && !item.unlocked ? "Скрытое достижение" : item.displayName;
      const desc = document.createElement("div");
      desc.className = "ach-desc";
      desc.textContent = item.hidden && !item.unlocked
        ? "Подробности откроются после получения"
        : (item.description || item.apiName);
      body.appendChild(name);
      body.appendChild(desc);

      if (!item.unlocked && typeof item.progressMax === "number" && item.progressMax > 0) {
        const pr = document.createElement("div");
        pr.className = "row-between";
        const track = document.createElement("div");
        track.className = "progress-track grow";
        const fill = document.createElement("div");
        fill.className = "progress-fill progress-fill-accent";
        fill.style.width = `${Math.min(100, Math.round(((item.progressCur || 0) / item.progressMax) * 100))}%`;
        track.appendChild(fill);
        const txt = document.createElement("span");
        txt.className = "muted mono";
        txt.textContent = `${item.progressCur || 0} / ${item.progressMax}`;
        pr.appendChild(track);
        pr.appendChild(txt);
        body.appendChild(pr);
      } else {
        const dt = document.createElement("div");
        dt.className = "ach-date mono";
        dt.textContent = item.unlocked ? formatEarnedDate(item.earnedTime) : "Закрыто";
        body.appendChild(dt);
      }

      card.appendChild(art);
      card.appendChild(body);
      el.achList.appendChild(card);
    }
  }

  function ensureActiveNote() {
    if (notes.length === 0) {
      notes = [{ id: "note_1", title: "Заметка 1", content: "", pinned: false, opacity: 75 }];
    }
    if (!notes.some((n) => n.id === activeNoteId)) {
      activeNoteId = notes[0].id;
    }
    return notes.find((n) => n.id === activeNoteId);
  }

  function renderNotes() {
    const cur = ensureActiveNote();
    while (el.notesTabs.firstChild) el.notesTabs.removeChild(el.notesTabs.firstChild);
    for (const n of notes) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "ach-filter" + (n.id === cur.id ? " active" : "");
      btn.textContent = n.title || "Заметка";
      btn.addEventListener("click", () => {
        activeNoteId = n.id;
        renderNotes();
      });
      el.notesTabs.appendChild(btn);
    }
    if (notes.length < 8) {
      const addBtn = document.createElement("button");
      addBtn.type = "button";
      addBtn.className = "ach-filter";
      addBtn.textContent = "+ Новая";
      addBtn.addEventListener("click", () => {
        const id = `note_${Date.now()}`;
        notes.push({ id, title: `Заметка ${notes.length + 1}`, content: "", pinned: false, opacity: 75 });
        activeNoteId = id;
        renderNotes();
        scheduleSaveNotes();
      });
      el.notesTabs.appendChild(addBtn);
    }

    if (document.activeElement !== el.noteTitleInput) {
      el.noteTitleInput.value = cur.title;
    }
    if (document.activeElement !== el.noteContentInput) {
      el.noteContentInput.value = cur.content;
    }
    el.notePinCheck.checked = Boolean(cur.pinned);
    el.noteOpacitySlider.value = String(cur.opacity || 75);
    el.noteOpacityVal.textContent = `${cur.opacity || 75}%`;
    renderPinnedNoteWidget();
  }

  function scheduleSaveNotes() {
    el.noteSaveBadge.textContent = "Сохранение…";
    if (noteSaveTimer) clearTimeout(noteSaveTimer);
    noteSaveTimer = setTimeout(async () => {
      const gid = activeGameId();
      if (!invoke || !gid) {
        el.noteSaveBadge.textContent = "Локально";
        return;
      }
      try {
        notes = await invoke("save_game_notes", { gameId: gid, notes });
        el.noteSaveBadge.textContent = "Сохранено";
        renderPinnedNoteWidget();
      } catch (err) {
        el.noteSaveBadge.textContent = "Ошибка";
        showStatus(String(err), true);
      }
    }, 350);
  }

  async function refreshAchievements() {
    const gid = activeGameId();
    if (!invoke || !gid) return;
    try {
      achSnapshot = await invoke("get_game_achievements", { gameId: gid });
      renderAchievements();
    } catch {}
  }

  async function refreshNotes() {
    const gid = activeGameId();
    if (!invoke || !gid) return;
    try {
      notes = await invoke("get_game_notes", { gameId: gid });
      renderNotes();
    } catch {}
  }

  let lastOverlayGameId = null;

  function applyOverlayState(st) {
    overlayState = st;
    const gid = activeGameId();
    if (gid !== lastOverlayGameId) {
      lastOverlayGameId = gid;
      notes = [];
      achSnapshot = null;
      if (gid) {
        refreshNotes();
        refreshAchievements();
      }
    }
    el.interactiveLayer.classList.toggle("hidden", !st?.interactive);
    if (st?.activeTab === "achievements") {
      openWindow("achievements");
    } else if (st?.activeTab === "actions") {
      openWindow("notes");
    }
    applyWindowsDom();
    renderLobbyAndMods();
    renderPinnedNoteWidget();
    updateClockAndTimer();
  }

  async function closeOverlay(restoreFocus = true) {
    closeCtxMenu();
    if (!invoke) return;
    try {
      const st = await invoke("set_overlay_interactive", {
        interactive: false,
        tab: null,
        restoreFocus: restoreFocus !== false,
      });
      applyOverlayState(st);
    } catch {}
  }

  async function sendConfigMessage(mentionName) {
    const game = currentGameProfile();
    const name = overlayState?.attachedGameName || game?.inspection?.gameName || appState?.session?.gameName || "Игра";
    const mods = game?.inspection?.modManifest?.mods?.length || 0;
    const tr = uiSettings?.hostTransport || "iroh";
    let themeCode = "";
    if (invoke && uiSettings?.themePreset === "custom" && uiSettings.customPalette) {
      try {
        themeCode = " · " + (await invoke("encode_palette_code", { palette: uiSettings.customPalette }));
      } catch {}
    }
    const prefix = mentionName ? `@${mentionName} ` : "";
    const text = `${prefix}Конфиг: ${name} · транспорт ${tr} · модов ${mods}${themeCode}`;
    if (!invoke) {
      showStatus("Конфиг отправлен в чат комнаты", false);
      return;
    }
    try {
      appState = await invoke("send_chat_message", { text, kind: "config" });
      renderLobbyAndMods();
      showStatus("Конфиг отправлен в чат комнаты", false);
    } catch (err) {
      showStatus(String(err), true);
    }
  }

  async function copyRoomInvite(asLink) {
    if (!invoke) {
      showStatus(asLink ? "Ссылка скопирована" : "Код LM-… скопирован", false);
      return;
    }
    const code = uiSettings?.lastSession?.inviteCode || "";
    if (!code) {
      showStatus("Код приглашения доступен в окне комнаты лаунчера", true);
      return;
    }
    const text = asLink ? `https://darirok2.github.io/LocalMulti/join/#${code}` : code;
    try {
      await invoke("write_clipboard_text", { text });
      showStatus(asLink ? "Ссылка скопирована" : "Код LM-… скопирован", false);
    } catch {
      showStatus("Не удалось скопировать", true);
    }
  }

  function setupWindowInteractions() {
    for (const id of WIN_IDS) {
      const node = el.wins[id];
      if (!node) continue;
      node.addEventListener("pointerdown", () => {
        if (winState[id]?.open && focusedWin !== id) {
          bringToFront(id);
        }
      });
    }

    for (const handle of document.querySelectorAll("[data-drag-for]")) {
      const winId = handle.getAttribute("data-drag-for");
      handle.addEventListener("dblclick", (ev) => {
        if (ev.target.closest("button")) return;
        resetLayout();
      });
      handle.addEventListener("pointerdown", (ev) => {
        if (ev.button !== 0 || ev.target.closest("button, input, textarea, select")) return;
        closeCtxMenu();
        bringToFront(winId);
        const st = winState[winId];
        dragState = {
          mode: "move",
          winId,
          startX: ev.clientX,
          startY: ev.clientY,
          origX: st.x,
          origY: st.y,
          origW: st.w,
          origH: st.h,
        };
        el.wins[winId].classList.add("is-dragging");
        try { handle.setPointerCapture(ev.pointerId); } catch {}
        ev.preventDefault();
      });
    }

    for (const handle of document.querySelectorAll("[data-resize-for]")) {
      const winId = handle.getAttribute("data-resize-for");
      handle.addEventListener("pointerdown", (ev) => {
        if (ev.button !== 0) return;
        closeCtxMenu();
        bringToFront(winId);
        const st = winState[winId];
        dragState = {
          mode: "resize",
          winId,
          startX: ev.clientX,
          startY: ev.clientY,
          origX: st.x,
          origY: st.y,
          origW: st.w,
          origH: st.h,
        };
        el.wins[winId].classList.add("is-dragging");
        try { handle.setPointerCapture(ev.pointerId); } catch {}
        ev.preventDefault();
      });
    }

    window.addEventListener("pointermove", (ev) => {
      if (!dragState) return;
      const st = winState[dragState.winId];
      if (!st) return;
      const dx = ev.clientX - dragState.startX;
      const dy = ev.clientY - dragState.startY;
      if (dragState.mode === "move") {
        const c = clampWinRect({ x: dragState.origX + dx, y: dragState.origY + dy, w: st.w, h: st.h });
        st.x = c.x;
        st.y = c.y;
      } else {
        const c = clampWinRect({ x: dragState.origX, y: dragState.origY, w: dragState.origW + dx, h: dragState.origH + dy });
        st.w = c.w;
        st.h = c.h;
      }
      applyWindowsDom();
    });

    const endDrag = () => {
      if (!dragState) return;
      const node = el.wins[dragState.winId];
      if (node) node.classList.remove("is-dragging");
      dragState = null;
      saveLayout();
    };
    window.addEventListener("pointerup", endDrag);
    window.addEventListener("pointercancel", endDrag);

    for (const btn of document.querySelectorAll("[data-close-for]")) {
      const winId = btn.getAttribute("data-close-for");
      btn.addEventListener("click", (ev) => {
        ev.stopPropagation();
        closeWindow(winId);
      });
    }

    for (const id of WIN_IDS) {
      const dBtn = el.dockBtns[id];
      if (dBtn) {
        dBtn.addEventListener("click", () => toggleWindowFromDock(id));
      }
    }

    window.addEventListener("resize", () => {
      if (!isPreviewMode) closeCtxMenu();
      applyWindowsDom();
    });
  }

  function setupListeners() {
    // Global anti-browser context menu & shortcut blockers (capture phase)
    document.addEventListener("contextmenu", (ev) => {
      ev.preventDefault();
      if (ev.target.closest(".peer-row, .peer-chip")) return;
      if (isEditableTarget(ev.target)) {
        openEditableContextMenu(ev.target, ev.clientX, ev.clientY);
      } else {
        closeCtxMenu();
      }
    }, true);

    document.addEventListener("mousedown", (ev) => {
      if (el.ctxMenu && !el.ctxMenu.classList.contains("hidden") && !el.ctxMenu.contains(ev.target)) {
        closeCtxMenu();
      }
    }, true);

    window.addEventListener("blur", () => {
      if (!isPreviewMode) closeCtxMenu();
    });

    window.addEventListener("keydown", (ev) => {
      const key = (ev.key || "").toLowerCase();
      if (
        ev.key === "F5" ||
        ev.key === "F12" ||
        ((ev.ctrlKey || ev.metaKey) && (key === "r" || key === "p" || key === "s" || key === "u" || key === "f" || key === "g" || key === "=" || key === "+" || key === "-" || key === "0")) ||
        ((ev.ctrlKey || ev.metaKey) && ev.shiftKey && (key === "i" || key === "j" || key === "c" || key === "r")) ||
        (ev.altKey && (ev.key === "ArrowLeft" || ev.key === "ArrowRight"))
      ) {
        ev.preventDefault();
        return;
      }
      if (ev.key === "Escape") {
        if (el.ctxMenu && !el.ctxMenu.classList.contains("hidden")) {
          closeCtxMenu();
          return;
        }
        closeOverlay();
      }
    }, true);

    setupWindowInteractions();

    el.openModsQuickBtn.addEventListener("click", () => openWindow("mods"));
    el.openAchQuickBtn.addEventListener("click", () => openWindow("achievements"));
    el.dockResetBtn.addEventListener("click", resetLayout);
    el.dockLauncherBtn.addEventListener("click", async () => {
      if (!invoke) return;
      await closeOverlay(false);
      await invoke("focus_main_window");
    });
    el.dockCloseBtn.addEventListener("click", () => closeOverlay(true));

    for (const btn of el.filterBtns) {
      btn.addEventListener("click", () => {
        achFilter = btn.getAttribute("data-filter") || "all";
        for (const b of el.filterBtns) b.classList.toggle("active", b === btn);
        renderAchievements();
      });
    }

    el.copyLinkBtn.addEventListener("click", () => copyRoomInvite(true));
    el.copyCodeBtn.addEventListener("click", () => copyRoomInvite(false));
    el.modsShareCfgBtn.addEventListener("click", () => sendConfigMessage(""));

    async function setModProfile(profile) {
      const gid = activeGameId();
      if (!gid || !uiSettings) return;
      const next = {
        ...uiSettings,
        modProfiles: { ...(uiSettings.modProfiles || {}), [gid]: profile },
      };
      if (invoke) {
        try {
          uiSettings = await invoke("save_ui_settings", { newSettings: next });
        } catch (err) {
          showStatus(String(err), true);
          return;
        }
      } else {
        uiSettings = next;
      }
      renderLobbyAndMods();
      showStatus(
        profile === "vanilla"
          ? "Профиль модов: Ванилла (применится при следующем запуске)"
          : "Профиль модов: Кооп (применится при следующем запуске)",
        false
      );
    }
    el.modProfileVanilla.addEventListener("click", () => setModProfile("vanilla"));
    el.modProfileCoop.addEventListener("click", () => setModProfile("coop"));

    el.modsCopyThemeBtn.addEventListener("click", async () => {
      if (!invoke || !uiSettings) return;
      const pal = uiSettings.themePreset === "custom"
        ? uiSettings.customPalette
        : (PRESETS[uiSettings.themePreset] || PRESETS["1A_electric_cobalt"]);
      try {
        const code = await invoke("encode_palette_code", { palette: pal });
        await invoke("write_clipboard_text", { text: code });
        showStatus("Код темы LM-THEME скопирован", false);
      } catch (err) {
        showStatus(String(err), true);
      }
    });

    el.joinLobbyBtn.addEventListener("click", async () => {
      const gid = activeGameId();
      if (!invoke || !gid || !appState?.session?.gameLobbyId) return;
      try {
        await invoke("join_running_game_lobby", { gameId: gid, lobbyId: appState.session.gameLobbyId });
        showStatus("Команда входа в лобби отправлена игре", false);
      } catch (err) {
        showStatus(String(err), true);
      }
    });

    el.chatForm.addEventListener("submit", async (ev) => {
      ev.preventDefault();
      if (!invoke) return;
      const text = el.chatInput.value.trim();
      if (!text) return;
      try {
        appState = await invoke("send_chat_message", { text, kind: "chat" });
        el.chatInput.value = "";
        renderLobbyAndMods();
      } catch (err) {
        showStatus(String(err), true);
      }
    });

    el.noteTitleInput.addEventListener("input", () => {
      const cur = ensureActiveNote();
      cur.title = el.noteTitleInput.value;
      scheduleSaveNotes();
    });
    el.noteContentInput.addEventListener("input", () => {
      const cur = ensureActiveNote();
      cur.content = el.noteContentInput.value;
      scheduleSaveNotes();
    });
    el.notePinCheck.addEventListener("change", () => {
      const cur = ensureActiveNote();
      if (el.notePinCheck.checked) {
        for (const n of notes) n.pinned = false;
      }
      cur.pinned = el.notePinCheck.checked;
      renderPinnedNoteWidget();
      scheduleSaveNotes();
    });
    el.noteOpacitySlider.addEventListener("input", () => {
      const cur = ensureActiveNote();
      cur.opacity = Number(el.noteOpacitySlider.value) || 75;
      el.noteOpacityVal.textContent = `${cur.opacity}%`;
      renderPinnedNoteWidget();
      scheduleSaveNotes();
    });
    el.noteDeleteBtn.addEventListener("click", () => {
      const cur = ensureActiveNote();
      notes = notes.filter((n) => n.id !== cur.id);
      ensureActiveNote();
      renderNotes();
      scheduleSaveNotes();
    });
  }

  function runPreviewMode(mode) {
    isPreviewMode = true;
    document.body.classList.add("preview-mode");
    winState = defaultLayout();
    normalizeZIndices();
    uiSettings = {
      themePreset: "1A_electric_cobalt",
      overlayHotkey: "shift_tab_and_alt_l",
      overlayToastCorner: "bottom-right",
      hostTransport: "iroh",
      lastSession: { inviteCode: "LM-DEMO-CODE" },
    };
    applyTheme(uiSettings);
    overlayState = { interactive: mode !== "passive", attachedGameId: "g1", attachedGameName: "Echo Mates" };
    tunnelStatus = { provider: "iroh", activeMode: "expose", connectionKind: "direct_p2p", rttMs: 24 };
    appState = {
      playerName: "Игрок 1",
      games: [{
        id: "g1",
        inspection: {
          gameName: "Echo Mates",
          modManifest: {
            mods: [
              { name: "CoopCameraFix.dll", sizeBytes: 145408, source: "localmulti", sha256: "9f4a21c84e22" },
              { name: "SharedHudPatch.dll", sizeBytes: 90112, source: "localmulti", sha256: "41be77d28a01" },
            ],
          },
        },
      }],
      session: {
        status: "hosting",
        roomName: "Кооп-вечер",
        maxPlayers: 4,
        gameLobbyId: "109775240967234373",
        peers: [
          { playerName: "Игрок 1", isHost: true, pingMs: 0 },
          { playerName: "Друг", isHost: false, pingMs: 24 },
        ],
        chatMessages: [
          { id: 1, senderName: "Игрок 1", text: "Создал лобби, заходи по ссылке!", timestampDisplay: "14:09", kind: "chat" },
          { id: 2, senderName: "Друг", text: "Зашёл через iroh, пинг 24 мс.", timestampDisplay: "14:10", kind: "chat" },
          { id: 3, senderName: "Игрок 1", text: "@Друг Приглашаю в лобби «Echo Mates» [lobby:109775240967234373]", timestampDisplay: "14:11", kind: "invite" },
          { id: 4, senderName: "Игрок 1", text: "Конфиг: Echo Mates · транспорт iroh · модов 2", timestampDisplay: "14:12", kind: "config" },
        ],
      },
    };
    achSnapshot = {
      totalCount: 12,
      unlockedCount: 5,
      items: [
        { apiName: "ACH_FIRST_WIN", displayName: "Первая победа", description: "Завершите первый сектор в кооперативе", unlocked: true, earnedTime: 1797678240 },
        { apiName: "ACH_TEAM_WORK", displayName: "Командная работа", description: "Синхронно активируйте шлюз вместе с напарником", unlocked: true, earnedTime: 1797678660 },
        { apiName: "ACH_CLEAN_SIGNAL", displayName: "Чистый сигнал", description: "Пройдите уровень без единого разрыва связи", unlocked: true, earnedTime: 1797621480 },
        { apiName: "ACH_ENGINEER", displayName: "Инженер сектора", description: "Почините 10 энергоблоков за одну сессию", unlocked: false, progressCur: 7, progressMax: 10 },
        { apiName: "ACH_SECRET", displayName: "Скрытое", description: "", hidden: true, unlocked: false },
      ],
    };
    notes = [
      { id: "n1", title: "Сектор 3", content: "Код терминала: 4815-B\n• Взять ремкомплект у лифта\n• Бэкап мира перед боссом", pinned: true, opacity: 75 },
      { id: "n2", title: "Боссы", content: "Слабое место — задний энергоблок", pinned: false, opacity: 75 },
    ];
    activeNoteId = "n1";

    if (mode === "passive") {
      el.interactiveLayer.classList.add("hidden");
      renderNotes();
      renderToast({
        kind: "achievement",
        title: "Командная работа",
        body: "Синхронно активируйте шлюз вместе с напарником",
      });
      return;
    }

    el.interactiveLayer.classList.remove("hidden");
    if (mode === "overlap") {
      winState.lobby = { open: true, x: 18, y: 62, w: 320, h: 580, z: 42 };
      winState.chat = { open: true, x: 894, y: 62, w: 368, h: 580, z: 43 };
      winState.achievements = { open: true, x: 318, y: 86, w: 404, h: 500, z: 44 };
      winState.notes = { open: true, x: 642, y: 152, w: 360, h: 430, z: 45 };
      topZ = 46;
      focusedWin = "notes";
    } else if (mode === "achievements") {
      winState.lobby.open = false;
      winState.chat.open = false;
      winState.achievements = { open: true, x: 420, y: 78, w: 440, h: 536, z: 45 };
      focusedWin = "achievements";
    } else if (mode === "notes") {
      winState.lobby.open = false;
      winState.chat.open = false;
      winState.notes = { open: true, x: 436, y: 88, w: 408, h: 492, z: 45 };
      focusedWin = "notes";
    } else if (mode === "mods") {
      winState.lobby.open = false;
      winState.chat.open = false;
      winState.mods = { open: true, x: 440, y: 82, w: 400, h: 520, z: 45 };
      focusedWin = "mods";
    } else {
      winState.lobby = { open: true, x: 18, y: 62, w: 320, h: 580, z: 44 };
      winState.chat = { open: true, x: 894, y: 62, w: 368, h: 580, z: 43 };
      focusedWin = "lobby";
    }

    applyWindowsDom();
    renderLobbyAndMods();
    renderAchievements();
    renderNotes();
    updateClockAndTimer();

    if (mode === "overlap") {
      const friend = appState.session.peers[1];
      openPeerContextMenu(friend, 194, 336);
    }
  }

  async function init() {
    const preview = new URLSearchParams(window.location.search).get("preview");
    winState = loadLayout();
    normalizeZIndices();
    focusedWin = pickTopOpenWindow() || "lobby";
    setupListeners();
    if (preview) {
      runPreviewMode(preview);
      return;
    }
    applyWindowsDom();
    if (!invoke) return;
    try {
      uiSettings = await invoke("get_ui_settings");
      applyTheme(uiSettings);
    } catch {}
    try { appState = await invoke("get_state"); } catch {}
    try { tunnelStatus = await invoke("get_tunnel_status"); } catch {}
    try { applyOverlayState(await invoke("get_overlay_state")); } catch {}
    await Promise.all([refreshAchievements(), refreshNotes()]);
    setInterval(updateClockAndTimer, 1000);

    if (listen) {
      await listen("ui-settings-changed", (ev) => { uiSettings = ev.payload; applyTheme(uiSettings); });
      await listen("daemon-state", (ev) => { appState = ev.payload; renderLobbyAndMods(); });
      await listen("overlay-state-changed", (ev) => applyOverlayState(ev.payload));
      await listen("overlay-toast", (ev) => { if (ev.payload) renderToast(ev.payload); });
      await listen("achievements-updated", refreshAchievements);
      await listen("game-notes-updated", refreshNotes);
    }

    const pluginSlotEl = document.getElementById("ovPluginWidgets");
    if (pluginSlotEl && invoke) {
      invoke("get_plugin_ui_slots", { slot: "overlay.widgets", context: {} })
        .then((contribs) => {
          pluginSlotEl.textContent = "";
          let count = 0;
          for (const c of contribs || []) {
            for (const node of c.nodes || []) {
              if (node.type === "badge") {
                const b = document.createElement("span");
                b.className = "badge badge-accent";
                b.textContent = String(node.label || "");
                pluginSlotEl.appendChild(b);
                count += 1;
              } else if (node.type === "text") {
                const s = document.createElement("div");
                s.className = node.muted ? "muted" : "";
                s.textContent = String(node.text || "");
                pluginSlotEl.appendChild(s);
                count += 1;
              }
            }
          }
          pluginSlotEl.classList.toggle("hidden", count === 0);
        })
        .catch(() => {});
    }
  }

  window.addEventListener("DOMContentLoaded", init);
})();
