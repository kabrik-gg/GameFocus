(() => {
  const tauri = window.__TAURI__ || null;
  const mockApi = window.__GAMEFOCUS_MOCK__ || null;

  window.addEventListener(
    "contextmenu",
    (e) => {
      e.preventDefault();
    },
    true
  );

  async function invokeCmd(cmd, args = {}) {
    if (tauri?.core?.invoke) {
      return await tauri.core.invoke(cmd, args);
    }
    if (mockApi?.invoke) {
      return await mockApi.invoke(cmd, args);
    }
    throw new Error("Tauri IPC недоступен");
  }

  async function listenEvt(name, handler) {
    if (tauri?.event?.listen) {
      return await tauri.event.listen(name, (ev) => handler(ev.payload));
    }
    if (mockApi?.listen) {
      return mockApi.listen(name, handler);
    }
    return () => {};
  }

  const TAB_TITLES = {
    overview: "Обзор",
    games: "Игры",
    rules: "Правила",
    stats: "Статистика",
    settings: "Настройки",
  };

  const ACTION_LABELS = {
    Ignore: "Белый список (не трогать)",
    EcoQoSOnly: "Только EcoQoS",
    BelowNormal: "Ниже обычного + EcoQoS",
    Idle: "Низкий (Idle) + EcoQoS",
    Suspend: "Заморозить (Suspend)",
  };

  const PROFILE_LABELS = {
    Default: "Обычный",
    Relaxed: "Комфорт",
    Competitive: "Турнирный",
  };

  const SOURCE_LABELS = {
    Steam: "Steam",
    Epic: "Epic",
    GOG: "GOG",
    Riot: "Riot",
    Ubisoft: "Ubisoft",
    BattleNet: "Battle.net",
    EaApp: "EA App",
    Xbox: "Xbox",
    GameBar: "Game Bar",
    DiscordDb: "Discord",
    Direct3D: "D3D",
    Manual: "Вручную",
  };

  const state = {
    tab: "overview",
    bootstrap: null,
    overviewMode: "throttled", // throttled | all
    overviewSearch: "",
    overviewSort: "ram_desc", // ram_desc | ram_asc | cpu_desc | name_asc | pid_asc
    gameSearch: "",
    rulesScopeGameId: "",
    rulesFilter: "all", // all | whitelist | custom
    rulesSearch: "",
    logsOpen: false,
    logSearch: "",
    pickerTarget: null, // "game" | "rule"
    pickerProcesses: [],
    pickerSearch: "",
    isRecordingHotkey: false,
    hotkeyHint: "",
    toastTimer: null,
    editingProfileGameId: null,
    settingsTab: "general", // general | diagnostics
    diagnostics: null,
    diagnosticsLoading: false,
    updateCheck: null,
    updateChecking: false,
  };

  function esc(str) {
    return String(str ?? "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;")
      .replace(/'/g, "&#39;");
  }

  function showToast(msg, durationMs = 3000) {
    if (!msg) return;
    const el = document.getElementById("toast");
    el.textContent = msg;
    el.classList.remove("hidden");
    clearTimeout(state.toastTimer);
    state.toastTimer = setTimeout(() => el.classList.add("hidden"), durationMs);
  }

  function applyTheme(resolved) {
    document.documentElement.setAttribute("data-theme", resolved === "light" ? "light" : "dark");
  }

  function formatMb(mb) {
    const val = Number(mb) || 0;
    if (val >= 1000) return `${Math.round(val).toLocaleString("ru-RU")} МБ`;
    return `${val.toFixed(1)} МБ`;
  }

  function formatRamSmart(mb) {
    const val = Number(mb) || 0;
    if (val >= 1024) return `${(val / 1024).toFixed(1)} ГБ`;
    return `${Math.round(val)} МБ`;
  }

  function formatDuration(secs) {
    const s = Math.max(0, Math.round(Number(secs) || 0));
    const h = Math.floor(s / 3600);
    const m = Math.floor((s % 3600) / 60);
    const rem = s % 60;
    if (h > 0) return `${h} ч ${m} мин`;
    if (m > 0) return `${m} мин ${rem} с`;
    return `${rem} с`;
  }

  function normalizeProcName(name) {
    return String(name || "")
      .trim()
      .replace(/\.exe$/i, "")
      .toLowerCase();
  }

  function isAlwaysThrottledRule(name) {
    const norm = normalizeProcName(name);
    if (!norm) return false;
    const rules = state.bootstrap?.config?.Rules || [];
    return rules.some((r) => normalizeProcName(r.ProcessName) === norm && r.Action !== "Ignore");
  }

  function renderAlwaysThrottleBtnHtml(procName) {
    const inRules = isAlwaysThrottledRule(procName);
    if (inRules) {
      return `<button class="btn-sm" disabled style="opacity:0.6; cursor:default;">В правилах</button>`;
    }
    return `<button class="btn-sm" data-always-throttle="${esc(procName)}">Всегда ограничивать в играх</button>`;
  }

  async function alwaysThrottleInGames(procName) {
    const norm = normalizeProcName(procName);
    if (!norm) return;
    state.bootstrap.config = await invokeCmd("add_or_update_rule", {
      scopeGameId: null,
      processName: norm,
      action: "Idle",
      note: "Stutter Blame",
    });
    showToast(`${norm}.exe: правило «Всегда ограничивать в играх (Idle)» добавлено`);
    if (state.tab === "overview") {
      patchOverviewDynamic();
    } else {
      renderCurrentTab();
    }
  }

  function formatLogTime(ts) {
    if (!ts) return "--:--:--";
    const d = new Date(ts);
    if (Number.isNaN(d.getTime())) return String(ts).slice(11, 19);
    return d.toLocaleTimeString("ru-RU", { hour12: false });
  }

  function formatDateShort(ts) {
    if (!ts) return "—";
    const d = new Date(ts);
    if (Number.isNaN(d.getTime())) return String(ts);
    return d.toLocaleString("ru-RU", {
      day: "2-digit",
      month: "2-digit",
      hour: "2-digit",
      minute: "2-digit",
    });
  }

  function sortItems(items) {
    const arr = [...items];
    switch (state.overviewSort) {
      case "ram_desc":
        arr.sort((a, b) => (b.working_set_mb || 0) - (a.working_set_mb || 0));
        break;
      case "ram_asc":
        arr.sort((a, b) => (a.working_set_mb || 0) - (b.working_set_mb || 0));
        break;
      case "cpu_desc":
        arr.sort((a, b) => (b.cpu_percent || 0) - (a.cpu_percent || 0));
        break;
      case "vram_desc":
        arr.sort(
          (a, b) =>
            (b.vram_mb || 0) - (a.vram_mb || 0) ||
            (b.gpu_percent || 0) - (a.gpu_percent || 0)
        );
        break;
      case "name_asc":
        arr.sort((a, b) => (a.process_name || "").localeCompare(b.process_name || ""));
        break;
      case "pid_asc":
        arr.sort((a, b) => (a.pid || 0) - (b.pid || 0));
        break;
    }
    return arr;
  }

  function renderChrome() {
    const b = state.bootstrap;
    if (!b) return;
    const snap = b.snapshot || {};
    document.getElementById("tb-tab-title").textContent = TAB_TITLES[state.tab] || "Обзор";
    const adminBadge = document.getElementById("tb-admin-badge");
    adminBadge.textContent = b.is_elevated ? "Администратор" : "Ограниченные права";

    const dot = document.getElementById("rail-state-dot");
    dot.className = "state-dot";
    if (!snap.is_monitoring_enabled && !snap.is_forced_game_mode) {
      dot.classList.add("paused");
      dot.title = "Мониторинг на паузе";
    } else if (snap.temporary_pause_remaining_seconds != null) {
      dot.classList.add("temp-pause");
      dot.title = `Временная пауза (${snap.temporary_pause_remaining_seconds} с)`;
    } else if (snap.is_game_mode_active) {
      dot.classList.add("active");
      dot.title = "Игровой режим активен";
    } else {
      dot.title = "Ожидание игры";
    }

    document.querySelectorAll("#rail-nav .rail-btn").forEach((btn) => {
      btn.classList.toggle("active", btn.dataset.tab === state.tab);
    });
    const verEl = document.querySelector(".ver-tag");
    if (verEl && b.app_version) {
      verEl.textContent = `v${b.app_version}`;
    }

    const logs = snap.recent_logs || [];
    const latest = logs[logs.length - 1];
    document.getElementById("footer-latest").textContent = latest
      ? `${formatLogTime(latest.timestamp)} · ${latest.message}`
      : "Готов к работе · Ожидание событий";
    document.getElementById("btn-toggle-logs").textContent = state.logsOpen
      ? `Журнал событий (${logs.length}) ▾`
      : `Журнал событий (${logs.length}) ▴`;

    if (state.logsOpen) renderLogsDrawer();
  }

  function renderLogsDrawer() {
    const body = document.getElementById("log-drawer-body");
    const logs = state.bootstrap?.snapshot?.recent_logs || [];
    const q = state.logSearch.trim().toLowerCase();
    const filtered = logs
      .filter((entry) => !q || (entry.message || "").toLowerCase().includes(q))
      .slice()
      .reverse();
    if (!filtered.length) {
      body.innerHTML = `<div class="empty-state" style="padding:18px;">Записей не найдено</div>`;
      return;
    }
    body.innerHTML = filtered
      .map(
        (e) =>
          `<div class="log-line"><span class="log-ts">${esc(formatLogTime(e.timestamp))}</span><span>${esc(e.message)}</span></div>`
      )
      .join("");
  }

  function buildOverviewHeroHtml() {
    const b = state.bootstrap;
    const snap = b.snapshot;
    const cfg = b.config;
    const totalRamControlled = (snap.throttled_processes || []).reduce(
      (sum, p) => sum + (p.working_set_mb || 0),
      0
    );
    const trackedGamesCount =
      (cfg.ManualGames || []).filter((g) => g.IsEnabled).length +
      (b.discovered_games || []).filter((g) => g.IsEnabled).length;

    let title = "Ожидание игры";
    let badgeText = "Мониторинг активен";
    let badgeCls = "";
    if (!snap.is_monitoring_enabled && !snap.is_forced_game_mode) {
      title = "Мониторинг на паузе";
      badgeText = "Пауза";
      badgeCls = "paused";
    } else if (snap.temporary_pause_remaining_seconds != null) {
      title = "Временная пауза ограничений";
      badgeText = `Осталось ${snap.temporary_pause_remaining_seconds} с`;
      badgeCls = "warning";
    } else if (snap.is_game_mode_active) {
      const names = (snap.active_games || []).map((g) => g.name).filter(Boolean);
      title = names.length ? names.join(", ") : "Принудительный игровой режим";
      badgeText = snap.is_forced_game_mode ? "Принудительный режим" : "Игровой режим активен";
      badgeCls = "active";
    }

    const pills = [];
    if (snap.is_game_mode_active) {
      if (snap.is_cpu_sets_active) {
        const topoKind = b.cpu_topology?.kind;
        const cpuSetLabel =
          topoKind === "AmdVcacheCcd"
            ? "CCD CPU Sets"
            : topoKind === "IntelHybrid"
              ? "E-Cores CPU Sets"
              : "CPU Sets";
        pills.push(`<span class="opt-pill"><strong>${cpuSetLabel}</strong> фон</span>`);
      }
      if (snap.active_profile_has_overrides) {
        pills.push(`<span class="opt-pill"><strong>Индивид. профиль</strong></span>`);
      } else if (snap.active_profile && snap.active_profile !== "Default") {
        pills.push(
          `<span class="opt-pill">Профиль: <strong>${esc(PROFILE_LABELS[snap.active_profile] || snap.active_profile)}</strong></span>`
        );
      }
      if (snap.is_game_dscp_active) {
        pills.push(`<span class="opt-pill"><strong>DSCP 46</strong> сеть</span>`);
      }
      if (snap.is_high_timer_active) {
        pills.push(`<span class="opt-pill"><strong>0.5 ms</strong> таймер</span>`);
      }
      if (snap.is_torrent_controlled) {
        pills.push(`<span class="opt-pill"><strong>Торрент</strong> ограничен</span>`);
      }
      if (snap.is_windows_update_paused) {
        pills.push(`<span class="opt-pill"><strong>WU / Search</strong> пауза</span>`);
      }
      if ((snap.frozen_work_apps_count || 0) > 0) {
        pills.push(
          `<span class="opt-pill"><strong>Work Freeze</strong> ${snap.frozen_work_apps_count}</span>`
        );
      }
      if ((snap.paused_updaters_count || 0) > 0) {
        pills.push(
          `<span class="opt-pill"><strong>Апдейтеры</strong> ${snap.paused_updaters_count}</span>`
        );
      }
      if ((snap.audio_protected_count || 0) > 0) {
        pills.push(
          `<span class="opt-pill"><strong>WASAPI</strong> ${snap.audio_protected_count}</span>`
        );
      }
      if (snap.live_fps != null) {
        const low =
          snap.live_one_percent_low_fps != null
            ? ` · 1% ${Math.round(snap.live_one_percent_low_fps)}`
            : "";
        pills.push(`<span class="opt-pill"><strong>FPS</strong> ${Math.round(snap.live_fps)}${low}</span>`);
      } else if (snap.is_etw_active) {
        pills.push(`<span class="opt-pill"><strong>ETW</strong> активен</span>`);
      }
      if ((snap.ping_guard_active_count || 0) > 0) {
        pills.push(
          `<span class="opt-pill"><strong>Ping Guard</strong> ${snap.ping_guard_active_count}</span>`
        );
      }
      if ((snap.stutter_count || 0) > 0) {
        pills.push(`<span class="opt-pill"><strong>Фризы</strong> ${snap.stutter_count}</span>`);
      }
      if ((snap.stutter_guard_active_count || 0) > 0) {
        pills.push(
          `<span class="opt-pill"><strong>Stutter Guard</strong> ${snap.stutter_guard_active_count}</span>`
        );
      }
      if ((snap.gpu_vram_frozen_count || 0) > 0) {
        pills.push(
          `<span class="opt-pill"><strong>VRAM Freeze</strong> ${snap.gpu_vram_frozen_count}</span>`
        );
      }
      if (snap.is_wallpaper_paused) {
        pills.push(`<span class="opt-pill"><strong>Живые обои</strong> пауза</span>`);
      }
      if (snap.is_display_managed) {
        pills.push(`<span class="opt-pill"><strong>Экран</strong> игровой</span>`);
      }
      if (snap.has_battery && snap.is_on_battery) {
        const pct = snap.battery_percent != null ? ` ${snap.battery_percent}%` : "";
        pills.push(`<span class="opt-pill"><strong>Батарея</strong>${pct}</span>`);
      }
    } else {
      pills.push(
        `<span class="opt-pill">Отслеживается игр: <strong>${trackedGamesCount}</strong></span>`
      );
      pills.push(
        `<span class="opt-pill">По умолчанию: <strong>${esc(ACTION_LABELS[cfg.DefaultAction] || cfg.DefaultAction)}</strong></span>`
      );
      if (cfg.LowerBackgroundMemoryPriority) {
        pills.push(`<span class="opt-pill"><strong>Memory Priority: Very Low</strong></span>`);
      }
      if (cfg.ThrottleSession0BackgroundInGame) {
        pills.push(`<span class="opt-pill"><strong>Session 0</strong> службы</span>`);
      }
      if (snap.has_battery && snap.is_on_battery) {
        const pct = snap.battery_percent != null ? ` ${snap.battery_percent}%` : "";
        pills.push(`<span class="opt-pill"><strong>Батарея</strong>${pct}</span>`);
      }
    }

    const pauseLabel = snap.is_monitoring_enabled ? "Пауза" : "Возобновить";
    const tempLabel =
      snap.temporary_pause_remaining_seconds != null ? "Отменить паузу" : "Пауза 5 мин";
    const forceLabel = snap.is_forced_game_mode ? "Отключить" : "Вкл. вручную";

    return `
      <div class="hero-left">
        <div class="hero-title-line">
          <span class="hero-title">${esc(title)}</span>
          <span class="status-badge ${badgeCls}">${esc(badgeText)}</span>
        </div>
        <div class="opt-pills">${pills.join("")}</div>
      </div>
      <div class="hero-right">
        <div class="quick-stats">
          <div class="qs-item">
            <div class="qs-val">${(snap.throttled_processes || []).length}</div>
            <div class="qs-lbl">процессов</div>
          </div>
          <div class="qs-item">
            <div class="qs-val">${esc(formatMb(totalRamControlled))}</div>
            <div class="qs-lbl">под контролем</div>
          </div>
          <div class="qs-item">
            <div class="qs-val">${snap.system_memory_load_percent ?? 0}%</div>
            <div class="qs-lbl">ОЗУ ПК</div>
          </div>
        </div>
        <button class="btn" id="btn-ov-toggle-mon">${pauseLabel}</button>
        ${
          snap.is_game_mode_active || snap.temporary_pause_remaining_seconds != null
            ? `<button class="btn" id="btn-ov-temp-pause">${tempLabel}</button>`
            : ""
        }
        <button class="btn accent" id="btn-ov-force">${forceLabel}</button>
      </div>
    `;
  }

  function buildOverviewSuggestHtml() {
    const sg = state.bootstrap?.snapshot?.suggested_game;
    if (!sg) return "";
    return `
      <div class="suggest-banner">
        <div>
          <strong>Похоже, запущена игра:</strong> ${esc(sg.display_name)}
          <span class="mono" style="color:var(--text-secondary); margin-left:8px;">(${esc(sg.process_name)}.exe)</span>
        </div>
        <div style="display:flex; gap:8px;">
          <button class="btn-sm" id="btn-sg-dismiss">Скрыть</button>
          <button class="btn accent" style="height:26px; font-size:12px;" id="btn-sg-accept">Добавить в игры</button>
        </div>
      </div>
    `;
  }

  function buildOverviewStutterBannerHtml() {
    const snap = state.bootstrap?.snapshot;
    const latest = snap?.is_game_mode_active && (snap.recent_stutters || [])[0];
    if (!latest) return "";
    const details = [
      `CPU ${Number(latest.cpu_percent || 0).toFixed(1)}%`,
      `Диск ${Number(latest.disk_mb_per_sec || 0).toFixed(1)} МБ/с`,
    ];
    if ((latest.page_faults_per_sec || 0) >= 100) {
      details.push(`Page Faults ${Math.round(latest.page_faults_per_sec)}/с`);
    }
    if ((latest.network_kbps || 0) >= 64) {
      details.push(`Сеть ${Math.round(latest.network_kbps)} КБ/с`);
    }
    return `
      <div class="stutter-banner">
        <div>
          <strong>Stutter Blame:</strong> фриз ${Math.round(latest.frame_time_ms || 0)} мс —
          виновник <span class="mono">${esc(latest.culprit_process)}.exe</span>
          <span class="tag s0" style="margin-left:6px;">${esc(latest.dominant_cause)}</span>
          ${latest.auto_escalated ? `<span class="tag ok" style="margin-left:4px;">Авто-прижат</span>` : ""}
          <span style="font-size:11.5px; color:var(--text-secondary); margin-left:8px;">${esc(details.join(" · "))}</span>
        </div>
        <div style="display:flex; gap:8px; flex-shrink:0;">
          ${renderAlwaysThrottleBtnHtml(latest.culprit_process)}
        </div>
      </div>
    `;
  }

  function matchesSearchTokens(fields, query) {
    const tokens = String(query || "")
      .trim()
      .toLowerCase()
      .split(/\s+/)
      .filter(Boolean);
    if (!tokens.length) return true;
    const haystack = fields.filter(Boolean).join(" ").toLowerCase();
    return tokens.every((tok) => haystack.includes(tok));
  }

  function matchesOverviewQuery(p, query, isThrottledMode) {
    if (!String(query || "").trim()) return true;
    const fields = [p.process_name, `${p.process_name || ""}.exe`, String(p.pid || "")];
    if (isThrottledMode) {
      fields.push(
        p.executable_path,
        p.applied_action,
        ACTION_LABELS[p.applied_action],
        p.reason_tag,
        p.eco_qos_enabled ? "ecoqos" : "",
        p.io_priority_lowered ? "i/o io" : "",
        p.memory_priority_lowered ? "ram" : "",
        p.cpu_sets_restricted ? "cpu sets" : "",
        p.is_pro_balance ? "probalance" : "",
        p.is_suspended ? "заморожен suspend" : "",
        (p.vram_mb || 0) >= 50 || (p.gpu_percent || 0) >= 2 ? "vram gpu" : ""
      );
    } else {
      fields.push(
        p.status_text,
        (p.vram_mb || 0) >= 50 || (p.gpu_percent || 0) >= 2 ? "vram gpu" : ""
      );
    }
    return matchesSearchTokens(fields, query);
  }

  function buildOverviewRowsHtml() {
    const snap = state.bootstrap.snapshot;
    const q = state.overviewSearch.trim();

    if (state.overviewMode === "throttled") {
      const list = sortItems(
        (snap.throttled_processes || []).filter((p) => matchesOverviewQuery(p, q, true))
      );
      if (!list.length) {
        return q
          ? `<div class="empty-state">По запросу «${esc(q)}» среди ограниченных процессов ничего не найдено</div>`
          : `<div class="empty-state">Сейчас нет ограниченных фоновых процессов. Запустите игру или нажмите «Вкл. вручную».</div>`;
      }
      return list
        .map((p) => {
          const tags = [];
          if (p.is_suspended) {
            if (p.reason_tag === "Work Freeze") {
              tags.push(`<span class="tag frozen">Work Freeze</span>`);
            } else if (p.reason_tag === "GPU/VRAM") {
              tags.push(`<span class="tag frozen">GPU/VRAM</span>`);
            } else if (p.reason_tag === "Stutter Guard") {
              tags.push(`<span class="tag frozen">Stutter Guard</span>`);
            } else if (p.reason_tag === "Апдейтер") {
              tags.push(`<span class="tag s0">Апдейтер</span>`);
            } else {
              tags.push(`<span class="tag frozen">Заморожен</span>`);
            }
          } else {
            tags.push(`<span class="tag">${esc(p.applied_action)}</span>`);
            if (p.eco_qos_enabled) tags.push(`<span class="tag">EcoQoS</span>`);
            if (p.io_priority_lowered) tags.push(`<span class="tag">I/O</span>`);
            if (p.cpu_sets_restricted) tags.push(`<span class="tag">CPU Sets</span>`);
          }
          if (p.memory_priority_lowered) tags.push(`<span class="tag ram">RAM</span>`);
          if (p.is_pro_balance) tags.push(`<span class="tag">ProBalance</span>`);
          if (p.reason_tag === "Stutter Guard" && !p.is_suspended) tags.push(`<span class="tag s0">Stutter Guard</span>`);
          if (p.reason_tag === "Ping Guard") tags.push(`<span class="tag s0">Ping Guard</span>`);
          if (p.reason_tag === "Апдейтер" && !p.is_suspended) tags.push(`<span class="tag s0">Апдейтер</span>`);
          if (p.reason_tag === "Session 0") tags.push(`<span class="tag s0">Session 0</span>`);

          const vramPart =
            (p.vram_mb || 0) >= 10 || (p.gpu_percent || 0) >= 1
              ? ` · VRAM ${Math.round(p.vram_mb || 0)} МБ${(p.gpu_percent || 0) >= 1 ? ` · GPU ${Math.round(p.gpu_percent)}%` : ""}`
              : "";
          const sub =
            (p.reason_tag === "Session 0"
              ? `PID ${p.pid} · Служба (без заморозки)`
              : `PID ${p.pid} · Пользовательская сессия`) + vramPart;

          return `
            <div class="grid-row cols-overview">
              <div>
                <div class="proc-name">${esc(p.process_name)}.exe</div>
                <div class="proc-sub">${esc(sub)}</div>
              </div>
              <div class="mono">${esc(formatMb(p.working_set_mb))} <span style="color:var(--text-muted); margin-left:8px;">${(p.cpu_percent || 0).toFixed(1)}%</span></div>
              <div class="badges">${tags.join("")}</div>
              <div class="row-actions">
                <button class="btn-sm" data-exempt-pid="${p.pid}">Снять</button>
                <button class="btn-sm" data-wl-name="${esc(p.process_name)}">Белый список</button>
              </div>
            </div>
          `;
        })
        .join("");
    }

    const list = sortItems(
      (snap.background_processes || []).filter((p) => matchesOverviewQuery(p, q, false))
    );
    if (!list.length) {
      return q
        ? `<div class="empty-state">По запросу «${esc(q)}» фоновые процессы не найдены</div>`
        : `<div class="empty-state">Фоновые процессы не найдены</div>`;
    }
    return list
      .map((p) => {
        const tagCls = p.is_throttled ? "ram" : p.is_whitelisted ? "ok" : "";
        const gpuSub =
          (p.vram_mb || 0) >= 10 || (p.gpu_percent || 0) >= 1
            ? ` · VRAM ${Math.round(p.vram_mb || 0)} МБ${(p.gpu_percent || 0) >= 1 ? ` · GPU ${Math.round(p.gpu_percent)}%` : ""}`
            : "";
        return `
          <div class="grid-row cols-overview">
            <div>
              <div class="proc-name">${esc(p.process_name)}.exe</div>
              <div class="proc-sub">PID ${p.pid}${esc(gpuSub)}</div>
            </div>
            <div class="mono">${esc(formatMb(p.working_set_mb))} <span style="color:var(--text-muted); margin-left:8px;">${(p.cpu_percent || 0).toFixed(1)}%</span></div>
            <div class="badges"><span class="tag ${tagCls}">${esc(p.status_text)}</span></div>
            <div class="row-actions">
              ${p.is_throttled ? `<button class="btn-sm" data-exempt-pid="${p.pid}">Снять</button>` : ""}
              ${!p.is_whitelisted ? `<button class="btn-sm" data-wl-name="${esc(p.process_name)}">Белый список</button>` : ""}
            </div>
          </div>
        `;
      })
      .join("");
  }

  function wireOverviewDynamicHandlers() {
    const b = state.bootstrap;
    document.getElementById("btn-ov-toggle-mon")?.addEventListener("click", async () => {
      b.config = await invokeCmd("toggle_monitoring");
      b.snapshot = await invokeCmd("get_monitor_snapshot");
      patchOverviewDynamic();
      renderChrome();
    });
    document.getElementById("btn-ov-temp-pause")?.addEventListener("click", async () => {
      await invokeCmd("toggle_temporary_pause");
      b.snapshot = await invokeCmd("get_monitor_snapshot");
      patchOverviewDynamic();
      renderChrome();
    });
    document.getElementById("btn-ov-force")?.addEventListener("click", async () => {
      await invokeCmd("toggle_force_mode");
      b.snapshot = await invokeCmd("get_monitor_snapshot");
      patchOverviewDynamic();
      renderChrome();
    });
    document.getElementById("btn-sg-accept")?.addEventListener("click", async () => {
      const sg = b.snapshot?.suggested_game;
      if (!sg) return;
      const sync = await invokeCmd("accept_suggested_game", {
        executablePath: sg.executable_path,
        displayName: sg.display_name,
      });
      b.config = sync.config;
      b.discovered_games = sync.discovered_games;
      b.gpu_preferences = sync.gpu_preferences;
      showToast(`Добавлена игра: ${sg.display_name}`);
    });
    document.getElementById("btn-sg-dismiss")?.addEventListener("click", async () => {
      const sg = b.snapshot?.suggested_game;
      if (!sg) return;
      b.config = await invokeCmd("dismiss_suggested_game", { processName: sg.process_name });
      patchOverviewDynamic();
    });

    document.querySelectorAll("#ov-table-body [data-exempt-pid]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const pid = Number(btn.getAttribute("data-exempt-pid"));
        await invokeCmd("exempt_process_for_session", { pid });
        showToast(`Ограничение снято для PID ${pid}`);
      });
    });
    document.querySelectorAll("#ov-table-body [data-wl-name]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const name = btn.getAttribute("data-wl-name");
        b.config = await invokeCmd("whitelist_process", {
          processName: name,
          note: "Добавлено из обзора",
        });
        showToast(`${name}.exe добавлен в белый список`);
      });
    });
    document.querySelectorAll("#ov-stutter-banner [data-always-throttle]").forEach((btn) => {
      btn.addEventListener("click", () => {
        alwaysThrottleInGames(btn.getAttribute("data-always-throttle"));
      });
    });
  }

  function syncOverviewCounts() {
    const snap = state.bootstrap?.snapshot || {};
    const tList = snap.throttled_processes || [];
    const aList = snap.background_processes || [];
    const q = state.overviewSearch.trim();
    const tCount = document.getElementById("ov-count-throttled");
    const aCount = document.getElementById("ov-count-all");
    const clearBtn = document.getElementById("ov-search-clear");
    if (clearBtn) clearBtn.classList.toggle("hidden", !q);
    if (tCount) {
      if (q && state.overviewMode === "throttled") {
        const matched = tList.filter((p) => matchesOverviewQuery(p, q, true)).length;
        tCount.textContent = `Ограниченные (${matched}/${tList.length})`;
      } else {
        tCount.textContent = `Ограниченные (${tList.length})`;
      }
    }
    if (aCount) {
      if (q && state.overviewMode === "all") {
        const matched = aList.filter((p) => matchesOverviewQuery(p, q, false)).length;
        aCount.textContent = `Все (${matched}/${aList.length})`;
      } else {
        aCount.textContent = `Все (${aList.length})`;
      }
    }
  }

  function patchOverviewDynamic() {
    if (state.tab !== "overview") return;
    const hero = document.getElementById("ov-hero");
    const suggest = document.getElementById("ov-suggest");
    const stutter = document.getElementById("ov-stutter-banner");
    const body = document.getElementById("ov-table-body");
    if (!hero || !body) return;
    hero.innerHTML = buildOverviewHeroHtml();
    suggest.innerHTML = buildOverviewSuggestHtml();
    if (stutter) stutter.innerHTML = buildOverviewStutterBannerHtml();
    syncOverviewCounts();
    body.innerHTML = buildOverviewRowsHtml();
    wireOverviewDynamicHandlers();
  }

  function renderOverview(ws) {
    ws.innerHTML = `
      <section class="hero-banner" id="ov-hero">${buildOverviewHeroHtml()}</section>
      <div id="ov-suggest">${buildOverviewSuggestHtml()}</div>
      <div id="ov-stutter-banner">${buildOverviewStutterBannerHtml()}</div>
      <section class="list-card">
        <div class="list-head">
          <div class="section-title">Фоновые процессы во время игры</div>
          <div class="list-controls">
            <div class="search-wrap">
              <input type="text" class="input-sm" id="ov-search" placeholder="Поиск по имени, .exe, PID, тегу..." value="${esc(state.overviewSearch)}" />
              <button type="button" class="search-clear ${state.overviewSearch.trim() ? "" : "hidden"}" id="ov-search-clear" title="Очистить поиск">×</button>
            </div>
            <button class="pill-switch ${state.overviewMode === "throttled" ? "active" : ""}" id="ov-count-throttled">Ограниченные (0)</button>
            <button class="pill-switch ${state.overviewMode === "all" ? "active" : ""}" id="ov-count-all">Все (0)</button>
            <select class="select-box" id="ov-sort" style="height:26px; font-size:12px;">
              <option value="ram_desc" ${state.overviewSort === "ram_desc" ? "selected" : ""}>RAM ↓</option>
              <option value="ram_asc" ${state.overviewSort === "ram_asc" ? "selected" : ""}>RAM ↑</option>
              <option value="cpu_desc" ${state.overviewSort === "cpu_desc" ? "selected" : ""}>CPU ↓</option>
              <option value="vram_desc" ${state.overviewSort === "vram_desc" ? "selected" : ""}>VRAM ↓</option>
              <option value="name_asc" ${state.overviewSort === "name_asc" ? "selected" : ""}>Имя ↑</option>
              <option value="pid_asc" ${state.overviewSort === "pid_asc" ? "selected" : ""}>PID ↑</option>
            </select>
          </div>
        </div>
        <div class="scroll-body">
          <div class="grid-row header cols-overview">
            <div>Процесс</div>
            <div>Память / CPU</div>
            <div>Режим ограничений</div>
            <div style="text-align:right;">Быстрое действие</div>
          </div>
          <div id="ov-table-body">${buildOverviewRowsHtml()}</div>
        </div>
      </section>
    `;
    syncOverviewCounts();

    const applyOvSearch = () => {
      syncOverviewCounts();
      document.getElementById("ov-table-body").innerHTML = buildOverviewRowsHtml();
      wireOverviewDynamicHandlers();
    };

    const ovSearchEl = document.getElementById("ov-search");
    ovSearchEl.addEventListener("input", (e) => {
      state.overviewSearch = e.target.value;
      applyOvSearch();
    });
    ovSearchEl.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && state.overviewSearch) {
        e.preventDefault();
        state.overviewSearch = "";
        ovSearchEl.value = "";
        applyOvSearch();
      }
    });
    document.getElementById("ov-search-clear").addEventListener("click", () => {
      state.overviewSearch = "";
      ovSearchEl.value = "";
      ovSearchEl.focus();
      applyOvSearch();
    });
    document.getElementById("ov-count-throttled").addEventListener("click", () => {
      state.overviewMode = "throttled";
      renderCurrentTab();
    });
    document.getElementById("ov-count-all").addEventListener("click", () => {
      state.overviewMode = "all";
      renderCurrentTab();
    });
    document.getElementById("ov-sort").addEventListener("change", (e) => {
      state.overviewSort = e.target.value;
      applyOvSearch();
    });
    wireOverviewDynamicHandlers();
  }

  function renderGames(ws) {
    const b = state.bootstrap;
    const cfg = b.config;
    const q = state.gameSearch.trim().toLowerCase();
    const combined = [...(cfg.ManualGames || []), ...(b.discovered_games || [])]
      .filter(
        (g) =>
          !q ||
          (g.Name || "").toLowerCase().includes(q) ||
          (g.ExecutableNames || []).some((e) => e.toLowerCase().includes(q))
      )
      .sort((a, b2) => {
        if (a.IsEnabled !== b2.IsEnabled) return a.IsEnabled ? -1 : 1;
        return (a.Name || "").localeCompare(b2.Name || "", "ru");
      });

    const gpuPrefs = b.gpu_preferences || {};

    ws.innerHTML = `
      <div class="card" style="padding:12px 18px;">
        <div class="scope-row">
          <input type="text" class="input-full" id="games-search" style="flex:1;" placeholder="Поиск по названию игры или .exe..." value="${esc(state.gameSearch)}" />
          <div style="display:flex; gap:8px;">
            <button class="btn" id="btn-games-rescan">Найти игры</button>
            <button class="btn" id="btn-games-running">+ Из запущенных</button>
            <button class="btn accent" id="btn-games-add-exe">+ Добавить .exe</button>
          </div>
        </div>
      </div>

      <section class="list-card">
        <div class="scroll-body">
          <div class="grid-row header cols-games">
            <div>Отсл.</div>
            <div>Игра</div>
            <div>Источник</div>
            <div>Профиль</div>
            <div>dGPU</div>
            <div>Путь / процессы</div>
            <div style="text-align:right;">Действие</div>
          </div>
          ${
            combined.length
              ? combined
                  .map((g) => {
                    const ov = (cfg.GameProfileOverrides || {})[g.Id];
                    const prof = ov?.Mode || (cfg.GameProfiles || {})[g.Id] || "Default";
                    const hasCustom =
                      hasGameCustomSettings(ov) ||
                      ((cfg.PerGameRules || {})[g.Id] || []).length > 0;
                    const hasExe = !!(g.ExecutablePath && g.ExecutablePath.trim());
                    const gpuOn = hasExe ? !!gpuPrefs[g.ExecutablePath.trim()] : false;
                    const pathLabel =
                      g.InstallDirectory ||
                      g.ExecutablePath ||
                      (g.ExecutableNames || []).join(", ");
                    return `
                      <div class="grid-row cols-games">
                        <div><input type="checkbox" ${g.IsEnabled ? "checked" : ""} data-game-en="${esc(g.Id)}" data-manual="${g.IsManual ? "1" : "0"}" /></div>
                        <div class="proc-name" title="${esc(g.Name)}">${esc(g.Name)}</div>
                        <div><span class="tag">${esc(SOURCE_LABELS[g.Source] || g.Source)}</span></div>
                        <div class="game-prof-cell">
                          <select class="select-box" style="flex:1; min-width:0; height:26px; font-size:12px;" data-game-prof="${esc(g.Id)}">
                            <option value="Default" ${prof === "Default" ? "selected" : ""}>Обычный</option>
                            <option value="Relaxed" ${prof === "Relaxed" ? "selected" : ""}>Комфорт</option>
                            <option value="Competitive" ${prof === "Competitive" ? "selected" : ""}>Турнирный</option>
                          </select>
                          <button class="btn-sm ${hasCustom ? "configured" : ""}" data-edit-prof="${esc(g.Id)}" title="Настроить индивидуальный профиль игры">Профиль${hasCustom ? " •" : ""}</button>
                        </div>
                        <div>${hasExe ? `<input type="checkbox" ${gpuOn ? "checked" : ""} data-gpu-exe="${esc(g.ExecutablePath.trim())}" title="Высокая производительность dGPU в Windows" />` : `<span style="color:var(--text-muted);">—</span>`}</div>
                        <div class="proc-sub" style="margin-top:0;" title="${esc(pathLabel)}">${esc(pathLabel)}</div>
                        <div style="text-align:right;">${g.IsManual ? `<button class="btn-danger" data-del-game="${esc(g.Id)}">Удалить</button>` : ""}</div>
                      </div>
                    `;
                  })
                  .join("")
              : `<div class="empty-state">Игры не найдены. Нажмите «Найти игры» или добавьте .exe вручную.</div>`
          }
        </div>
      </section>
    `;

    document.getElementById("games-search").addEventListener("input", (e) => {
      state.gameSearch = e.target.value;
      renderCurrentTab();
      const input = document.getElementById("games-search");
      input?.focus();
      input?.setSelectionRange(state.gameSearch.length, state.gameSearch.length);
    });
    document.getElementById("btn-games-rescan").addEventListener("click", async () => {
      const sync = await invokeCmd("rescan_games");
      b.config = sync.config;
      b.discovered_games = sync.discovered_games;
      b.gpu_preferences = sync.gpu_preferences;
      showToast(`Найдено игр: ${sync.discovered_games.length}`);
      renderCurrentTab();
    });
    document.getElementById("btn-games-add-exe").addEventListener("click", async () => {
      const res = await invokeCmd("pick_manual_game_exe");
      if (res) {
        b.config = res.config;
        b.discovered_games = res.discovered_games;
        b.gpu_preferences = res.gpu_preferences;
        showToast("Игра добавлена");
        renderCurrentTab();
      }
    });
    document.getElementById("btn-games-running").addEventListener("click", () => {
      openProcessPicker("game");
    });

    ws.querySelectorAll("[data-game-en]").forEach((cb) => {
      cb.addEventListener("change", async () => {
        const res = await invokeCmd("set_game_enabled", {
          id: cb.getAttribute("data-game-en"),
          isManual: cb.getAttribute("data-manual") === "1",
          enabled: cb.checked,
        });
        b.config = res.config;
        b.discovered_games = res.discovered_games;
        b.gpu_preferences = res.gpu_preferences;
        renderCurrentTab();
      });
    });

    ws.querySelectorAll("[data-game-prof]").forEach((sel) => {
      sel.addEventListener("change", async () => {
        b.config = await invokeCmd("set_game_profile", {
          id: sel.getAttribute("data-game-prof"),
          profile: sel.value,
        });
      });
    });

    ws.querySelectorAll("[data-edit-prof]").forEach((btn) => {
      btn.addEventListener("click", () => {
        openProfileModal(btn.getAttribute("data-edit-prof"));
      });
    });

    ws.querySelectorAll("[data-gpu-exe]").forEach((cb) => {
      cb.addEventListener("change", async () => {
        b.gpu_preferences = await invokeCmd("set_game_gpu_preference", {
          executablePath: cb.getAttribute("data-gpu-exe"),
          highPerformance: cb.checked,
        });
        showToast(cb.checked ? "dGPU (высокая производительность) включён" : "Настройка dGPU сброшена");
      });
    });

    ws.querySelectorAll("[data-del-game]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const res = await invokeCmd("remove_manual_game", { id: btn.getAttribute("data-del-game") });
        b.config = res.config;
        b.discovered_games = res.discovered_games;
        b.gpu_preferences = res.gpu_preferences;
        renderCurrentTab();
      });
    });
  }

  function filterRulesForView(scopeRules) {
    const q = state.rulesSearch.trim();
    return scopeRules
      .filter((r) => {
        if (state.rulesFilter === "whitelist") return r.Action === "Ignore";
        if (state.rulesFilter === "custom") return r.Action !== "Ignore";
        return true;
      })
      .filter((r) =>
        matchesSearchTokens(
          [r.ProcessName, `${r.ProcessName || ""}.exe`, r.Action, ACTION_LABELS[r.Action], r.Note],
          q
        )
      )
      .slice()
      .sort((a, b2) => (a.ProcessName || "").localeCompare(b2.ProcessName || ""));
  }

  function buildRulesRowsHtml(scopeRules) {
    const filtered = filterRulesForView(scopeRules);
    const q = state.rulesSearch.trim();
    if (!filtered.length) {
      return q
        ? `<div class="empty-state">По запросу «${esc(q)}» правила не найдены</div>`
        : `<div class="empty-state">Список правил в этой категории пуст</div>`;
    }
    return filtered
      .map(
        (r) => `
          <div class="grid-row cols-rules">
            <div class="mono" style="color:var(--text-primary);">${esc(r.ProcessName)}.exe</div>
            <div>
              <select class="select-box" style="width:100%; height:28px;" data-rule-action="${esc(r.ProcessName)}">
                ${Object.entries(ACTION_LABELS)
                  .map(
                    ([k, lbl]) =>
                      `<option value="${k}" ${r.Action === k ? "selected" : ""}>${esc(lbl)}</option>`
                  )
                  .join("")}
              </select>
            </div>
            <div style="font-size:12px; color:var(--text-secondary);">${esc(r.Note || "—")}</div>
            <div style="text-align:right;"><button class="btn-danger" data-rule-del="${esc(r.ProcessName)}">Удалить</button></div>
          </div>
        `
      )
      .join("");
  }

  function wireRulesRowHandlers(scopeId) {
    const b = state.bootstrap;
    document.querySelectorAll("#rules-list-body [data-rule-action]").forEach((sel) => {
      sel.addEventListener("change", async () => {
        b.config = await invokeCmd("add_or_update_rule", {
          scopeGameId: scopeId || null,
          processName: sel.getAttribute("data-rule-action"),
          action: sel.value,
          note: "",
        });
      });
    });
    document.querySelectorAll("#rules-list-body [data-rule-del]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        b.config = await invokeCmd("remove_rule", {
          scopeGameId: scopeId || null,
          processName: btn.getAttribute("data-rule-del"),
        });
        renderCurrentTab();
      });
    });
  }

  function renderRules(ws) {
    const b = state.bootstrap;
    const cfg = b.config;
    const allGames = [...(cfg.ManualGames || []), ...(b.discovered_games || [])]
      .filter((g) => g.IsEnabled)
      .sort((a, b2) => (a.Name || "").localeCompare(b2.Name || "", "ru"));

    const scopeId = state.rulesScopeGameId;
    const scopeRules = scopeId
      ? (cfg.PerGameRules || {})[scopeId] || []
      : cfg.Rules || [];

    const totalCount = scopeRules.length;
    const wlCount = scopeRules.filter((r) => r.Action === "Ignore").length;
    const customCount = totalCount - wlCount;
    const matchedCount = filterRulesForView(scopeRules).length;

    ws.innerHTML = `
      <div class="card">
        <div class="scope-row">
          <div class="scope-left">
            <div class="field-inline">
              <span>Область:</span>
              <select class="select-box" id="rules-scope">
                <option value="">Все игры (общие правила)</option>
                ${allGames
                  .map(
                    (g) =>
                      `<option value="${esc(g.Id)}" ${scopeId === g.Id ? "selected" : ""}>${esc(g.Name)}</option>`
                  )
                  .join("")}
              </select>
            </div>
            <div class="field-inline">
              <span>По умолчанию:</span>
              <select class="select-box" id="rules-default-action">
                ${Object.entries(ACTION_LABELS)
                  .map(
                    ([k, lbl]) =>
                      `<option value="${k}" ${cfg.DefaultAction === k ? "selected" : ""}>${esc(lbl)}</option>`
                  )
                  .join("")}
              </select>
            </div>
          </div>
          <div style="display:flex; gap:6px;">
            <button class="pill-switch ${state.rulesFilter === "all" ? "active" : ""}" data-rf="all">Все (${totalCount})</button>
            <button class="pill-switch ${state.rulesFilter === "whitelist" ? "active" : ""}" data-rf="whitelist">Белый список (${wlCount})</button>
            <button class="pill-switch ${state.rulesFilter === "custom" ? "active" : ""}" data-rf="custom">Особые (${customCount})</button>
          </div>
        </div>
        <div class="presets-bar">
          <div class="presets-left">
            <span>Быстрые пресеты:</span>
            <button class="btn-sm" data-preset="cloud">+ Облака</button>
            <button class="btn-sm" data-preset="launchers">+ Лаунчеры</button>
            <button class="btn-sm" data-preset="wallpapers">+ Обои и RGB</button>
            <button class="btn-sm" data-preset="browsers">+ Браузеры и IDE</button>
          </div>
          <span style="font-size:11.5px; color:var(--text-muted);">Не перезаписывают ваши правила</span>
        </div>
      </div>

      <div class="card" style="padding:12px 18px;">
        <div class="add-rule-form">
          <input type="text" class="input-full" id="rule-add-proc" placeholder="Имя процесса (например chrome)" />
          <button class="btn" id="btn-rule-pick">Выбрать...</button>
          <select class="select-box" id="rule-add-action" style="height:32px;">
            ${Object.entries(ACTION_LABELS)
              .map(([k, lbl]) => `<option value="${k}">${esc(lbl)}</option>`)
              .join("")}
          </select>
          <input type="text" class="input-full" id="rule-add-note" placeholder="Заметка" />
          <button class="btn accent" id="btn-rule-add">+ Правило</button>
        </div>
      </div>

      <section class="list-card">
        <div class="list-head">
          <div style="display:flex; align-items:center; gap:8px;">
            <span class="section-title">Правила процессов</span>
            <span style="font-size:12px; color:var(--text-muted);" id="rules-match-count">(${matchedCount})</span>
          </div>
          <div class="search-wrap">
            <input type="text" class="input-sm" id="rules-search" placeholder="Поиск по процессу, .exe, действию, заметке..." value="${esc(state.rulesSearch)}" />
            <button type="button" class="search-clear ${state.rulesSearch.trim() ? "" : "hidden"}" id="rules-search-clear" title="Очистить поиск">×</button>
          </div>
        </div>
        <div class="scroll-body">
          <div class="grid-row header cols-rules">
            <div>Процесс</div>
            <div>Действие во время игры</div>
            <div>Заметка</div>
            <div style="text-align:right;">Удаление</div>
          </div>
          <div id="rules-list-body">${buildRulesRowsHtml(scopeRules)}</div>
        </div>
      </section>

      <div style="display:flex; justify-content:space-between; font-size:12px; color:var(--text-muted); padding:0 2px;">
        <span>Правила выбранной игры перекрывают общие. Системные процессы, античиты и сама игра защищены всегда.</span>
        <span>Для Session 0 заморозка отключена</span>
      </div>
    `;

    const applyRulesSearch = () => {
      const clearBtn = document.getElementById("rules-search-clear");
      if (clearBtn) clearBtn.classList.toggle("hidden", !state.rulesSearch.trim());
      const countEl = document.getElementById("rules-match-count");
      if (countEl) countEl.textContent = `(${filterRulesForView(scopeRules).length})`;
      document.getElementById("rules-list-body").innerHTML = buildRulesRowsHtml(scopeRules);
      wireRulesRowHandlers(scopeId);
    };

    const rulesSearchEl = document.getElementById("rules-search");
    rulesSearchEl.addEventListener("input", (e) => {
      state.rulesSearch = e.target.value;
      applyRulesSearch();
    });
    rulesSearchEl.addEventListener("keydown", (e) => {
      if (e.key === "Escape" && state.rulesSearch) {
        e.preventDefault();
        state.rulesSearch = "";
        rulesSearchEl.value = "";
        applyRulesSearch();
      }
    });
    document.getElementById("rules-search-clear").addEventListener("click", () => {
      state.rulesSearch = "";
      rulesSearchEl.value = "";
      rulesSearchEl.focus();
      applyRulesSearch();
    });

    document.getElementById("rules-scope").addEventListener("change", (e) => {
      state.rulesScopeGameId = e.target.value;
      renderCurrentTab();
    });
    document.getElementById("rules-default-action").addEventListener("change", async (e) => {
      cfg.DefaultAction = e.target.value;
      b.config = (await invokeCmd("update_config", { config: cfg, reEvaluate: true })).config;
    });
    ws.querySelectorAll("[data-rf]").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.rulesFilter = btn.getAttribute("data-rf");
        renderCurrentTab();
      });
    });
    ws.querySelectorAll("[data-preset]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const res = await invokeCmd("apply_rule_preset", {
          presetId: btn.getAttribute("data-preset"),
        });
        if (res.config) b.config = res.config;
        showToast(res.message);
        renderCurrentTab();
      });
    });
    document.getElementById("btn-rule-pick").addEventListener("click", () => {
      openProcessPicker("rule");
    });
    document.getElementById("btn-rule-add").addEventListener("click", async () => {
      const proc = document.getElementById("rule-add-proc").value.trim();
      if (!proc) {
        showToast("Введите имя процесса");
        return;
      }
      const action = document.getElementById("rule-add-action").value;
      const note = document.getElementById("rule-add-note").value.trim();
      b.config = await invokeCmd("add_or_update_rule", {
        scopeGameId: scopeId || null,
        processName: proc,
        action,
        note,
      });
      showToast(`Правило сохранено: ${proc}`);
      renderCurrentTab();
    });
    wireRulesRowHandlers(scopeId);
  }

  function renderStats(ws) {
    const b = state.bootstrap;
    const sessions = b.sessions || [];
    const totalSessions = sessions.length;
    const totalSecs = sessions.reduce((s, r) => s + (r.DurationSeconds || 0), 0);
    const trimmedSessions = sessions.filter((r) => (r.TotalTrimmedMb || 0) > 0);
    const totalTrimmedMb = trimmedSessions.reduce(
      (s, r) => s + (r.TotalTrimmedMb || 0),
      0
    );
    const avgTrimmedMb = trimmedSessions.length
      ? totalTrimmedMb / trimmedSessions.length
      : 0;
    const avgCpu = totalSessions
      ? (
          sessions.reduce((s, r) => s + (r.AvgBackgroundCpuPercent || 0), 0) /
          totalSessions
        ).toFixed(1)
      : "0.0";

    // 7-day chart
    const today = new Date();
    today.setHours(0, 0, 0, 0);
    const days = [];
    for (let i = 6; i >= 0; i--) {
      const d = new Date(today);
      d.setDate(today.getDate() - i);
      const mins = sessions
        .filter((s) => {
          const sd = new Date(s.StartedAtUtc);
          return (
            sd.getFullYear() === d.getFullYear() &&
            sd.getMonth() === d.getMonth() &&
            sd.getDate() === d.getDate()
          );
        })
        .reduce((acc, s) => acc + (s.DurationSeconds || 0) / 60, 0);
      days.push({
        label: d.toLocaleDateString("ru-RU", { day: "2-digit", month: "2-digit" }),
        mins,
      });
    }
    const maxMins = Math.max(1, ...days.map((d) => d.mins));

    // Top offenders aggregated across sessions
    const offendersMap = new Map();
    for (const s of sessions) {
      for (const off of s.TopBackgroundOffenders || []) {
        const key = (off.ProcessName || "").toLowerCase();
        if (!key) continue;
        const prev = offendersMap.get(key) || {
          name: off.ProcessName,
          ram: 0,
          cpu: 0,
        };
        prev.ram = Math.max(prev.ram, off.PeakRamMb || 0);
        prev.cpu = Math.max(prev.cpu, off.PeakCpuPercent || 0);
        offendersMap.set(key, prev);
      }
    }
    const topOffenders = Array.from(offendersMap.values())
      .sort((a, b2) => b2.cpu * 10 + b2.ram / 100 - (a.cpu * 10 + a.ram / 100))
      .slice(0, 3);

    const lastSession = sessions.length ? sessions[sessions.length - 1] : null;
    const stutterCulpritsMap = new Map();
    for (const s of sessions) {
      for (const c of s.TopStutterCulprits || []) {
        const key = normalizeProcName(c.ProcessName);
        if (!key) continue;
        const prev = stutterCulpritsMap.get(key) || {
          name: c.ProcessName,
          count: 0,
          cause: c.DominantCause || "CPU",
          peakScore: 0,
        };
        prev.count += c.StutterCount || 0;
        if ((c.PeakScore || 0) >= prev.peakScore) {
          prev.peakScore = c.PeakScore || 0;
          prev.cause = c.DominantCause || prev.cause;
        }
        stutterCulpritsMap.set(key, prev);
      }
    }
    const topStutterCulprits = Array.from(stutterCulpritsMap.values())
      .sort((a, b2) => b2.count - a.count || b2.peakScore - a.peakScore)
      .slice(0, 3);

    const isInAnyRule = (name) => {
      const norm = normalizeProcName(name);
      if (!norm) return true;
      return (b.config?.Rules || []).some((r) => normalizeProcName(r.ProcessName) === norm);
    };

    const lastCulpritNames = [];
    if (lastSession) {
      const seen = new Set();
      for (const c of lastSession.TopStutterCulprits || []) {
        const norm = normalizeProcName(c.ProcessName);
        if (norm && !seen.has(norm) && !isInAnyRule(norm)) {
          seen.add(norm);
          lastCulpritNames.push(norm);
        }
      }
      for (const o of lastSession.TopBackgroundOffenders || []) {
        const norm = normalizeProcName(o.ProcessName);
        if (
          norm &&
          !seen.has(norm) &&
          !isInAnyRule(norm) &&
          ((o.PeakCpuPercent || 0) >= 3 || (o.PeakRamMb || 0) >= 250)
        ) {
          seen.add(norm);
          lastCulpritNames.push(norm);
        }
      }
    }
    const postGameNames = lastCulpritNames.slice(0, 5);
    const allStutterNames = topStutterCulprits
      .map((c) => normalizeProcName(c.name))
      .filter((n) => n && !isInAnyRule(n));

    const lastBeforeAfterCardHtml = lastSession
      ? (() => {
          const baseCpu =
            lastSession.BaselineBackgroundCpuPercent != null
              ? `${Number(lastSession.BaselineBackgroundCpuPercent).toFixed(1)}%`
              : "—";
          const gameCpu = `${Number(lastSession.AvgBackgroundCpuPercent || 0).toFixed(1)}%`;
          const savedCpu =
            lastSession.CpuSavedPercent != null && lastSession.CpuSavedPercent > 0
              ? `−${Number(lastSession.CpuSavedPercent).toFixed(1)}%`
              : "0.0%";
          const fpsStr =
            lastSession.AvgFps != null
              ? `${Math.round(lastSession.AvgFps)} FPS`
              : "—";
          const lowStr =
            lastSession.OnePercentLowFps != null
              ? `1% Low: ${Math.round(lastSession.OnePercentLowFps)} FPS`
              : "ETW FPS не активен";
          const postActionHtml = postGameNames.length
            ? `
              <div class="post-game-action-bar">
                <span style="font-size:12px; color:var(--text-secondary);">
                  Замеченные в фоне: <span class="mono">${postGameNames.map((n) => `${esc(n)}.exe`).join(", ")}</span>
                </span>
                <button class="btn accent" id="btn-post-game-throttle">Ограничить топ-виновников навсегда</button>
              </div>
            `
            : "";
          return `
            <div class="card">
              <div class="section-title">Последняя сессия: До / После — ${esc(lastSession.GameName)}</div>
              <div class="kpi-strip" style="margin-top:10px;">
                <div class="kpi-cell">
                  <div class="kpi-label">Фон CPU (До → В игре)</div>
                  <div class="kpi-val">${esc(baseCpu)} → ${esc(gameCpu)}</div>
                  <div class="ba-sub">Сэкономлено: ${esc(savedCpu)}</div>
                </div>
                <div class="kpi-cell">
                  <div class="kpi-label">Освобождено SmartTrim</div>
                  <div class="kpi-val">${esc(formatRamSmart(lastSession.TotalTrimmedMb || 0))}</div>
                  <div class="ba-sub">ОЗУ до игры: ${lastSession.BaselineAvailableRamMb != null ? esc(formatRamSmart(lastSession.BaselineAvailableRamMb)) : "—"}</div>
                </div>
                <div class="kpi-cell">
                  <div class="kpi-label">Кадры (Avg / 1% Low)</div>
                  <div class="kpi-val">${esc(fpsStr)}</div>
                  <div class="ba-sub">${esc(lowStr)}</div>
                </div>
                <div class="kpi-cell">
                  <div class="kpi-label">Stutter / Ping Guard</div>
                  <div class="kpi-val">${lastSession.StutterCount || 0} / ${lastSession.PingSpikeInterventions || 0}</div>
                  <div class="ba-sub">Фризов / перехватов сети</div>
                </div>
              </div>
              ${postActionHtml}
            </div>
          `;
        })()
      : "";

    ws.innerHTML = `
      <div class="kpi-strip">
        <div class="kpi-cell">
          <div class="kpi-label">Игровых сессий</div>
          <div class="kpi-val">${totalSessions}</div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-label">Время в играх</div>
          <div class="kpi-val">${esc(formatDuration(totalSecs))}</div>
        </div>
        <div class="kpi-cell" title="Суммарно по всем сессиям: ${esc(formatRamSmart(totalTrimmedMb))}">
          <div class="kpi-label">Ср. SmartTrim за сессию</div>
          <div class="kpi-val">${esc(formatRamSmart(avgTrimmedMb))}</div>
        </div>
        <div class="kpi-cell">
          <div class="kpi-label">Средний фон CPU</div>
          <div class="kpi-val">${avgCpu}%</div>
        </div>
      </div>

      <div class="card">
        <div class="section-title">Активность за последние 7 дней</div>
        <div class="chart-bars">
          ${days
            .map((d) => {
              const h = d.mins > 0 ? Math.max(8, Math.round((d.mins / maxMins) * 76)) : 4;
              return `
                <div class="chart-col">
                  <div class="chart-min">${d.mins >= 1 ? `${Math.round(d.mins)} м` : ""}</div>
                  <div class="chart-bar" style="height:${h}px;"></div>
                  <div class="chart-day">${d.label}</div>
                </div>
              `;
            })
            .join("")}
        </div>
      </div>

      ${lastBeforeAfterCardHtml}

      ${
        topStutterCulprits.length
          ? `
        <div class="card">
          <div style="display:flex; align-items:center; justify-content:space-between; gap:10px;">
            <div class="section-title">Виновники фризов (Stutter Blame)</div>
            ${
              allStutterNames.length
                ? `<button class="btn-sm" id="btn-stutter-throttle-all">Ограничить всех (${allStutterNames.length})</button>`
                : ""
            }
          </div>
          <div class="offenders-grid">
            ${topStutterCulprits
              .map(
                (c) => `
              <div class="offender-box">
                <div class="mono" style="font-weight:600;">${esc(c.name)}.exe</div>
                <div style="font-size:12px; color:var(--text-secondary);">Фризов: ${c.count} · Причина: ${esc(c.cause)}</div>
                ${renderAlwaysThrottleBtnHtml(c.name)}
              </div>
            `
              )
              .join("")}
          </div>
        </div>
      `
          : ""
      }

      ${
        topOffenders.length
          ? `
        <div class="card">
          <div class="section-title">Самые прожорливые фоновые процессы</div>
          <div class="offenders-grid">
            ${topOffenders
              .map(
                (o) => `
              <div class="offender-box">
                <div class="mono" style="font-weight:600;">${esc(o.name)}.exe</div>
                <div style="font-size:12px; color:var(--text-secondary);">Пик RAM: ${esc(formatMb(o.ram))} · CPU: ${o.cpu.toFixed(1)}%</div>
                <button class="btn-sm" data-off-idle="${esc(o.name)}">+ В правила (Idle)</button>
              </div>
            `
              )
              .join("")}
          </div>
        </div>
      `
          : ""
      }

      <section class="list-card">
        <div class="list-head">
          <div class="section-title">История игровых сессий</div>
          <button class="btn-danger" id="btn-stats-clear">Очистить историю</button>
        </div>
        <div class="scroll-body">
          <div class="grid-row header cols-sessions">
            <div>Начало</div>
            <div>Игра</div>
            <div>Длительность</div>
            <div>Процессов</div>
            <div>SmartTrim</div>
            <div>Ср. CPU</div>
            <div>Standby</div>
          </div>
          ${
            sessions.length
              ? sessions
                  .slice()
                  .reverse()
                  .map(
                    (s) => `
                  <div class="grid-row cols-sessions">
                    <div class="mono" style="color:var(--text-secondary);">${esc(formatDateShort(s.StartedAtUtc))}</div>
                    <div class="proc-name">${esc(s.GameName)}</div>
                    <div class="mono">${esc(formatDuration(s.DurationSeconds))}</div>
                    <div class="mono">${s.PeakThrottledCount}</div>
                    <div class="mono">${esc(formatRamSmart(s.TotalTrimmedMb || 0))}</div>
                    <div class="mono">${(s.AvgBackgroundCpuPercent || 0).toFixed(1)}%</div>
                    <div class="mono">${s.StandbyPurgeCount || 0}</div>
                  </div>
                `
                  )
                  .join("")
              : `<div class="empty-state">Завершённых игровых сессий пока нет</div>`
          }
        </div>
      </section>
    `;

    document.getElementById("btn-stats-clear").addEventListener("click", async () => {
      b.sessions = await invokeCmd("clear_statistics");
      showToast("Статистика очищена");
      renderCurrentTab();
    });
    ws.querySelectorAll("[data-off-idle]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const name = btn.getAttribute("data-off-idle");
        b.config = await invokeCmd("add_or_update_rule", {
          scopeGameId: null,
          processName: name,
          action: "Idle",
          note: "Из топа статистики",
        });
        showToast(`${name}.exe добавлен в правила (Idle)`);
      });
    });
    ws.querySelectorAll("[data-always-throttle]").forEach((btn) => {
      btn.addEventListener("click", () => {
        alwaysThrottleInGames(btn.getAttribute("data-always-throttle"));
      });
    });
    document.getElementById("btn-post-game-throttle")?.addEventListener("click", async () => {
      if (!postGameNames.length) return;
      const res = await invokeCmd("add_rules_batch", {
        processNames: postGameNames,
        action: "Idle",
        note: "Из итогов последней сессии",
      });
      if (res.config) b.config = res.config;
      showToast(res.message);
      renderCurrentTab();
    });
    document.getElementById("btn-stutter-throttle-all")?.addEventListener("click", async () => {
      if (!allStutterNames.length) return;
      const res = await invokeCmd("add_rules_batch", {
        processNames: allStutterNames,
        action: "Idle",
        note: "Stutter Blame (все виновники)",
      });
      if (res.config) b.config = res.config;
      showToast(res.message);
      renderCurrentTab();
    });
  }

  function renderDiagnosticsSubtab(ws) {
    if (!state.diagnostics && !state.diagnosticsLoading) {
      state.diagnosticsLoading = true;
      invokeCmd("run_system_diagnostics")
        .then((items) => {
          state.diagnostics = items;
          state.diagnosticsLoading = false;
          if (state.tab === "settings" && state.settingsTab === "diagnostics") {
            renderCurrentTab();
          }
        })
        .catch(() => {
          state.diagnosticsLoading = false;
        });
    }

    const items = state.diagnostics || [];
    const statusLabel = (st) =>
      st === "ok" ? ["OK", "ok"] : st === "warn" ? ["Внимание", "s0"] : ["Инфо", "ram"];

    ws.innerHTML = `
      <div class="card" style="padding:10px 16px;">
        <div class="scope-row">
          <div style="display:flex; gap:8px; align-items:center;">
            <button class="pill-switch" id="btn-set-tab-general">Настройки</button>
            <button class="pill-switch active" id="btn-set-tab-diag">Диагностика ПК</button>
            <span style="font-size:12px; color:var(--text-muted); margin-left:8px;">
              Только чтение — параметры Windows не изменяются
            </span>
          </div>
          <button class="btn-sm" id="btn-diag-rerun">${state.diagnosticsLoading ? "Проверка..." : "Проверить заново"}</button>
        </div>
      </div>
      ${
        state.diagnosticsLoading && !items.length
          ? `<div class="empty-state">Чтение системных параметров Windows...</div>`
          : `
        <div class="diag-grid">
          ${items
            .map((item) => {
              const [lbl, cls] = statusLabel(item.status);
              return `
                <div class="diag-card">
                  <div class="diag-card-head">
                    <span class="diag-title">${esc(item.title)}</span>
                    <span class="tag ${cls}">${lbl}</span>
                  </div>
                  <div class="diag-val">${esc(item.current_value)}</div>
                  <div class="diag-rec">${esc(item.recommendation)}</div>
                </div>
              `;
            })
            .join("")}
        </div>
      `
      }
    `;

    document.getElementById("btn-set-tab-general").addEventListener("click", () => {
      state.settingsTab = "general";
      renderCurrentTab();
    });
    document.getElementById("btn-diag-rerun").addEventListener("click", async () => {
      state.diagnosticsLoading = true;
      renderCurrentTab();
      try {
        state.diagnostics = await invokeCmd("run_system_diagnostics");
      } finally {
        state.diagnosticsLoading = false;
        if (state.tab === "settings" && state.settingsTab === "diagnostics") {
          renderCurrentTab();
        }
      }
    });
  }

  function renderSettings(ws) {
    if (state.settingsTab === "diagnostics") {
      renderDiagnosticsSubtab(ws);
      return;
    }

    const b = state.bootstrap;
    const cfg = b.config;
    const plans = b.power_plans || [];
    const topo = b.cpu_topology || {};
    const dstats = b.discord_stats || {};

    const chk = (key, label) =>
      `<label class="check-label"><input type="checkbox" data-cfg-bool="${key}" ${cfg[key] ? "checked" : ""} /><span>${esc(label)}</span></label>`;

    const upd = state.updateCheck;
    const updateBannerHtml = upd
      ? upd.update_available
        ? `
          <div class="update-banner">
            <div>
              <strong>Доступна новая версия ${esc(upd.latest_version)}</strong>
              <span style="color:var(--text-secondary); margin-left:6px;">(текущая: v${esc(upd.current_version)})</span>
            </div>
            <div style="display:flex; gap:8px;">
              <button class="btn accent" id="btn-open-release">Открыть релиз на GitHub</button>
            </div>
          </div>
        `
        : `
          <div class="update-banner" style="border-color:var(--border);">
            <div>Установлена актуальная версия <span class="mono">v${esc(upd.current_version)}</span> (последняя: <span class="mono">${esc(upd.latest_version)}</span>)</div>
          </div>
        `
      : "";

    ws.innerHTML = `
      <div class="card" style="padding:10px 16px;">
        <div class="scope-row">
          <div style="display:flex; gap:8px; align-items:center;">
            <button class="pill-switch active" id="btn-set-tab-general">Настройки</button>
            <button class="pill-switch" id="btn-set-tab-diag">Диагностика ПК</button>
          </div>
          <span class="mono" style="color:var(--text-muted);">GameFocus v${esc(b.app_version || "1.0.0")}</span>
        </div>
      </div>

      <div class="settings-grid">
        <div class="settings-card">
          <div class="settings-card-title">Интерфейс, автозапуск и окна</div>
          <div class="setting-row">
            <span>Тема оформления</span>
            <select class="select-box" data-cfg-val="ThemePreference">
              <option value="System" ${cfg.ThemePreference === "System" ? "selected" : ""}>Системная</option>
              <option value="Dark" ${cfg.ThemePreference === "Dark" ? "selected" : ""}>Тёмная</option>
              <option value="Light" ${cfg.ThemePreference === "Light" ? "selected" : ""}>Светлая</option>
            </select>
          </div>
          ${chk("StartWithWindows", "Запускать вместе с Windows (Планировщик)")}
          ${chk("StartMinimizedToTray", "Запускать свёрнутым в трей")}
          ${chk("MinimizeToTrayOnClose", "При закрытии сворачивать в трей и выгружать WebView2")}
          ${chk("MinimizeToTrayOnMinimize", "При сворачивании (_) выгружать WebView2 в трей (−200 МБ ОЗУ)")}
          ${chk("AutoUnloadUiInGame", "Автовыгрузка окна в трей через 20 с в игре (если не в фокусе)")}
          ${chk("LowRamWebviewMode", "Облегчённый WebView2 (без GPU-процесса, действует при новом открытии окна)")}
          ${chk("ShowNotifications", "Показывать уведомления о смене режима")}
          <div class="setting-row">
            ${chk("ShowHudToast", "Компактный HUD-тост в игре (без перехвата фокуса)")}
            <button class="btn-sm" id="btn-test-hud">Тест HUD</button>
          </div>
          ${chk("EnableDoNotDisturbInGame", "Включать «Не беспокоить» во время игры")}
          <div style="font-size:11.5px; color:var(--text-muted);">
            Права: ${b.is_elevated ? "Администратор (полный доступ)" : "Пользователь"} · Планировщик: ${b.startup_synced ? "ОК" : "требует прав"}
          </div>
        </div>

        <div class="settings-card">
          <div class="settings-card-title">Мониторинг и обнаружение игр</div>
          <div class="setting-row">
            <span>Интервал проверки процессов</span>
            <select class="select-box" data-cfg-num="PollIntervalMs">
              ${[500, 1000, 2000, 3000, 5000]
                .map(
                  (v) =>
                    `<option value="${v}" ${cfg.PollIntervalMs === v ? "selected" : ""}>${v >= 1000 ? `${v / 1000} с` : `${v} мс`}</option>`
                )
                .join("")}
            </select>
          </div>
          <div class="setting-row">
            <span>Задержка восстановления после выхода</span>
            <select class="select-box" data-cfg-num="RestoreDelaySeconds">
              ${[0, 2, 5, 10, 15, 30]
                .map(
                  (v) =>
                    `<option value="${v}" ${cfg.RestoreDelaySeconds === v ? "selected" : ""}>${v} с</option>`
                )
                .join("")}
            </select>
          </div>
          <div class="setting-row">
            <label class="check-label"><input type="checkbox" data-cfg-bool="GlobalHotkeyEnabled" ${cfg.GlobalHotkeyEnabled ? "checked" : ""} /><span>Глобальная клавиша</span></label>
            <div style="display:flex; gap:6px; align-items:center;">
              <button class="btn-sm" id="btn-hotkey-rec">${state.isRecordingHotkey ? "Нажмите клавиши..." : esc(cfg.GlobalHotkeyPreset || "Ctrl+Alt+G")}</button>
              <button class="btn-sm" id="btn-hotkey-reset">Сброс</button>
            </div>
          </div>
          ${state.hotkeyHint ? `<div style="font-size:11.5px; color:var(--warning);">${esc(state.hotkeyHint)}</div>` : ""}
          ${chk("UnthrottleForegroundApp", "Снимать ограничения с активного окна (Alt-Tab)")}
          ${chk("SkipAudioPlayingProcesses", "Защищать процессы со звуком и микрофоном (WASAPI: Discord, музыка, OBS, браузер)")}
          ${chk("RequireVisibleGameWindow", "Требовать видимое окно игры")}
          ${chk("SuggestFullscreenGames", "Предлагать полноэкранные игры")}
          ${chk("DiscoverGameBarGames", "Отслеживать игры Xbox / Game Bar")}
          ${chk("AutoActivateOnD3dFullscreen", "Авторежим при полноэкранном D3D")}
          <div class="setting-row">
            ${chk("UseDiscordGameDatabase", `База игр Discord (${dstats.game_count || 0})`)}
            <button class="btn-sm" id="btn-refresh-discord">Обновить БД</button>
          </div>
        </div>

        <div class="settings-card">
          <div class="settings-card-title">Процессор и память (CPU / RAM / VRAM)</div>
          <div class="setting-row">
            <span>Топология CPU</span>
            <span class="mono" style="color:var(--text-secondary);">${esc(topo.topology_summary || "авто")}</span>
          </div>
          ${chk("BoostActiveGamePriority", "Повышать приоритет активной игры")}
          ${chk("RestrictBackgroundCpuAffinity", "Изолировать фоновые процессы через CPU Sets (фоновые ядра / CCD)")}
          <div style="font-size:11.5px; color:var(--text-muted); margin-top:-4px;">
            SetProcessDefaultCpuSets применяется только к фоновым процессам и не затрагивает игры и античиты.
          </div>
          ${chk("LowerBackgroundIoPriority", "Снижать дисковый I/O приоритет фона")}
          ${chk("LowerBackgroundMemoryPriority", "Снижать приоритет памяти (Memory Priority: Very Low)")}
          ${chk("ThrottleSession0BackgroundInGame", "Ограничивать безопасные службы (Session 0: без заморозки)")}
          <div class="setting-row">
            ${chk("SmartTrimEnabled", "SmartTrim при загрузке RAM от")}
            <select class="select-box" data-cfg-num="SmartTrimMemoryThresholdPercent">
              ${[0, 40, 50, 60, 70, 75, 80, 85, 90]
                .map(
                  (v) =>
                    `<option value="${v}" ${cfg.SmartTrimMemoryThresholdPercent === v ? "selected" : ""}>${v === 0 ? "Всегда" : `${v}%`}</option>`
                )
                .join("")}
            </select>
          </div>
          ${chk("SmartTrimOnGameStart", "Очищать RAM сразу при входе в игру (вкл. замороженные)")}
          ${chk("WorkToGameFreezeEnabled", "Work-to-Game Freeze: замораживать дерево процессов (браузеры, IDE, дочерние воркеры) + SmartTrim (Alt+Tab < 50 мс)")}
          <div class="setting-row">
            ${chk("FreezeHighVramBackgroundInGame", "Замораживать фон с высоким VRAM от (Alt+Tab < 50 мс)")}
            <select class="select-box" data-cfg-num="VramFreezeThresholdMb">
              ${[100, 150, 250, 400]
                .map(
                  (v) =>
                    `<option value="${v}" ${cfg.VramFreezeThresholdMb === v ? "selected" : ""}>${v} МБ</option>`
                )
                .join("")}
            </select>
          </div>
          <div class="setting-row">
            <label class="check-label"><input type="checkbox" data-cfg-bool="PurgeStandbyMemoryEnabled" ${cfg.PurgeStandbyMemoryEnabled ? "checked" : ""} /><span>Standby RAM (Low-Priority + объединение) ниже</span></label>
            <div style="display:flex; gap:6px; align-items:center;">
              <select class="select-box" data-cfg-num="StandbyPurgeThresholdMb">
                ${[1024, 1536, 2048, 3072, 4096]
                  .map(
                    (v) =>
                      `<option value="${v}" ${cfg.StandbyPurgeThresholdMb === v ? "selected" : ""}>${v} МБ</option>`
                  )
                  .join("")}
              </select>
              <button class="btn-sm" id="btn-purge-standby">Очистить</button>
            </div>
          </div>
          <div class="setting-row">
            <label class="check-label"><input type="checkbox" data-cfg-bool="ProBalanceEnabled" ${cfg.ProBalanceEnabled ? "checked" : ""} /><span>ProBalance (вне игр)</span></label>
            <div style="display:flex; gap:6px;">
              <select class="select-box" data-cfg-num="ProBalanceCpuThresholdPercent">
                ${[10, 15, 20, 30, 40, 50]
                  .map(
                    (v) =>
                      `<option value="${v}" ${cfg.ProBalanceCpuThresholdPercent === v ? "selected" : ""}>CPU ≥ ${v}%</option>`
                  )
                  .join("")}
              </select>
              <select class="select-box" data-cfg-num="ProBalanceTriggerSeconds">
                ${[1, 2, 3, 5, 10]
                  .map(
                    (v) =>
                      `<option value="${v}" ${cfg.ProBalanceTriggerSeconds === v ? "selected" : ""}>${v} с</option>`
                  )
                  .join("")}
              </select>
            </div>
          </div>
        </div>

        <div class="settings-card">
          <div class="settings-card-title">Система, экран, ноутбук и сеть</div>
          ${chk("PauseLiveWallpapersInGame", "Ставить живые обои на паузу (Wallpaper Engine / Lively)")}
          ${chk("MaximizeDisplayRefreshRateInGame", "Максимум герцовки основного монитора в игре (с откатом)")}
          ${chk("DisableSecondaryMonitorsInGame", "Отключать доп. мониторы в игре (только основной, с откатом)")}
          ${chk("HighTimerResolutionInGame", "Высокое разрешение системного таймера (0.5 ms)")}
          ${chk("PreferHighPerfGpuForGames", "Предпочитать dGPU для найденных игр")}
          <div class="setting-row">
            ${chk("SwitchPowerPlanInGame", "Схема питания в игре")}
            <select class="select-box" id="cfg-power-plan" style="max-width:215px;">
              ${plans
                .map(
                  (p) =>
                    `<option value="${esc(p.guid_string)}" ${(cfg.GamePowerPlanGuid || "").toLowerCase() === p.guid_string.toLowerCase() ? "selected" : ""}>${esc(p.name)}</option>`
                )
                .join("")}
            </select>
          </div>
          ${chk("UseRelaxedProfileOnBattery", "Мягкий профиль для ноутбука при питании от батареи")}
          ${chk("BatteryDisableHighTimer", "Отключать 0.5 мс таймер при работе от батареи")}
          <div class="setting-row">
            ${chk("BatteryAutoSwitchPowerPlan", "Схема от батареи")}
            <select class="select-box" id="cfg-battery-plan" style="max-width:215px;">
              ${plans
                .map(
                  (p) =>
                    `<option value="${esc(p.guid_string)}" ${(cfg.BatteryPowerPlanGuid || "").toLowerCase() === p.guid_string.toLowerCase() ? "selected" : ""}>${esc(p.name)}</option>`
                )
                .join("")}
            </select>
          </div>
          <div class="setting-row">
            <span>Действие для фона от батареи</span>
            <select class="select-box" data-cfg-val="BatteryDefaultAction">
              <option value="EcoQoSOnly" ${cfg.BatteryDefaultAction === "EcoQoSOnly" ? "selected" : ""}>Только EcoQoS</option>
              <option value="BelowNormal" ${cfg.BatteryDefaultAction === "BelowNormal" ? "selected" : ""}>Ниже обычного + EcoQoS</option>
              <option value="Idle" ${cfg.BatteryDefaultAction === "Idle" ? "selected" : ""}>Низкий (Idle) + EcoQoS</option>
            </select>
          </div>
          ${chk("PauseWindowsUpdateInGame", "Приостанавливать Windows Update и Delivery Optimization")}
          ${chk("PauseWindowsSearchInGame", "Приостанавливать индексацию Windows Search (WSearch)")}
          ${chk("PauseBackgroundUpdatersInGame", "Агрессивно приостанавливать фоновые апдейтеры (браузеры, Office, Adobe, облака)")}
          ${chk("DeferDefenderScanInGame", "Откладывать плановую проверку Защитника Windows")}
          ${chk("PrioritizeGameNetworkDscp", "Приоритет сетевого трафика игры (DSCP 46)")}
          <div class="setting-row">
            ${chk("ThrottleBackgroundNetworkInGame", "Лимит скорости сети фона (КБ/с)")}
            <select class="select-box" data-cfg-num="NetworkThrottleLimitKbps">
              ${[128, 256, 512, 1024, 2048, 5120]
                .map(
                  (v) =>
                    `<option value="${v}" ${cfg.NetworkThrottleLimitKbps === v ? "selected" : ""}>${v} КБ/с</option>`
                )
                .join("")}
            </select>
          </div>
          <div class="setting-row">
            ${chk("PingSpikeGuardEnabled", "Live Ping-Spike Guard (ETW в игре)")}
            <div style="display:flex; gap:6px;">
              <select class="select-box" data-cfg-num="PingSpikeThresholdKbps">
                ${[256, 512, 1024, 2048, 5120]
                  .map(
                    (v) =>
                      `<option value="${v}" ${cfg.PingSpikeThresholdKbps === v ? "selected" : ""}>≥ ${v} КБ/с</option>`
                  )
                  .join("")}
              </select>
              <select class="select-box" data-cfg-num="PingSpikeTriggerSeconds">
                ${[1, 2, 3, 5, 10]
                  .map(
                    (v) =>
                      `<option value="${v}" ${cfg.PingSpikeTriggerSeconds === v ? "selected" : ""}>${v} с</option>`
                  )
                  .join("")}
              </select>
            </div>
          </div>
          ${chk("StutterBlameEnabled", "Live Stutter Blame Engine (ETW-детектор виновников фризов)")}
          <div class="setting-row">
            ${chk("StutterBlameAutoThrottle", "Авто-реакция на рецидивистов")}
            <div style="display:flex; gap:6px;">
              <select class="select-box" data-cfg-num="StutterBlameAutoThreshold">
                ${[2, 3, 5]
                  .map(
                    (v) =>
                      `<option value="${v}" ${cfg.StutterBlameAutoThreshold === v ? "selected" : ""}>${v} фриза/60с</option>`
                  )
                  .join("")}
              </select>
              <select class="select-box" data-cfg-val="StutterBlameAutoAction">
                <option value="Idle" ${cfg.StutterBlameAutoAction === "Idle" ? "selected" : ""}>Idle</option>
                <option value="Suspend" ${cfg.StutterBlameAutoAction === "Suspend" ? "selected" : ""}>Заморозить</option>
              </select>
            </div>
          </div>
          <div class="setting-row">
            ${chk("TorrentControlEnabled", "Ограничивать торрент-клиент")}
            <div style="display:flex; gap:6px;">
              <select class="select-box" data-cfg-val="TorrentClientType">
                <option value="qBittorrent" ${cfg.TorrentClientType === "qBittorrent" ? "selected" : ""}>qBittorrent</option>
                <option value="Transmission" ${cfg.TorrentClientType === "Transmission" ? "selected" : ""}>Transmission</option>
              </select>
              <select class="select-box" data-cfg-val="TorrentActionMode">
                <option value="AltSpeed" ${cfg.TorrentActionMode === "AltSpeed" ? "selected" : ""}>Alt-Speed</option>
                <option value="PauseAll" ${cfg.TorrentActionMode === "PauseAll" ? "selected" : ""}>Пауза</option>
              </select>
            </div>
          </div>
          <div style="display:grid; grid-template-columns:1.3fr 0.7fr 0.7fr auto; gap:6px;">
            <input type="text" class="input-sm" style="width:100%;" id="cfg-torrent-url" value="${esc(cfg.TorrentWebUiUrl || "")}" placeholder="http://127.0.0.1:8080" />
            <input type="text" class="input-sm" style="width:100%;" id="cfg-torrent-user" value="${esc(cfg.TorrentUsername || "")}" placeholder="Логин" />
            <input type="password" class="input-sm" style="width:100%;" id="cfg-torrent-pass" value="${esc(cfg.TorrentPassword || "")}" placeholder="Пароль" />
            <button class="btn-sm" id="btn-test-torrent">Проверить</button>
          </div>
        </div>
      </div>

      <div class="card" style="padding:12px 18px;">
        <div class="scope-row">
          <div style="display:flex; gap:8px; flex-wrap:wrap;">
            <button class="btn" id="btn-cfg-export">Экспорт настроек...</button>
            <button class="btn" id="btn-cfg-import">Импорт настроек...</button>
            <button class="btn" id="btn-prof-export">Экспорт профилей...</button>
            <button class="btn" id="btn-prof-import">Импорт профилей...</button>
            <button class="btn" id="btn-cfg-folder">Открыть папку конфига</button>
            <button class="btn" id="btn-check-updates">${state.updateChecking ? "Проверка..." : "Проверить обновления"}</button>
          </div>
          <button class="btn-danger" id="btn-cfg-reset">Сбросить настройки по умолчанию</button>
        </div>
        ${updateBannerHtml}
      </div>
    `;

    document.getElementById("btn-set-tab-diag").addEventListener("click", () => {
      state.settingsTab = "diagnostics";
      renderCurrentTab();
    });

    const saveConfig = async (reEvaluate = true) => {
      const payload = await invokeCmd("update_config", { config: cfg, reEvaluate });
      b.config = payload.config;
      b.hotkey_ok = payload.hotkey_ok;
      b.startup_synced = payload.startup_synced;
      applyTheme(payload.resolved_theme);
    };

    ws.querySelectorAll("[data-cfg-bool]").forEach((cb) => {
      cb.addEventListener("change", () => {
        cfg[cb.getAttribute("data-cfg-bool")] = cb.checked;
        saveConfig(true);
      });
    });
    ws.querySelectorAll("[data-cfg-num]").forEach((sel) => {
      sel.addEventListener("change", () => {
        cfg[sel.getAttribute("data-cfg-num")] = Number(sel.value);
        saveConfig(true);
      });
    });
    ws.querySelectorAll("[data-cfg-val]").forEach((sel) => {
      sel.addEventListener("change", async () => {
        cfg[sel.getAttribute("data-cfg-val")] = sel.value;
        await saveConfig(true);
      });
    });

    document.getElementById("cfg-power-plan").addEventListener("change", (e) => {
      cfg.GamePowerPlanGuid = e.target.value;
      saveConfig(true);
    });
    document.getElementById("cfg-battery-plan").addEventListener("change", (e) => {
      cfg.BatteryPowerPlanGuid = e.target.value;
      saveConfig(true);
    });
    document.getElementById("cfg-torrent-url").addEventListener("change", (e) => {
      cfg.TorrentWebUiUrl = e.target.value.trim();
      saveConfig(false);
    });
    document.getElementById("cfg-torrent-user").addEventListener("change", (e) => {
      cfg.TorrentUsername = e.target.value;
      saveConfig(false);
    });
    document.getElementById("cfg-torrent-pass").addEventListener("change", (e) => {
      cfg.TorrentPassword = e.target.value;
      saveConfig(false);
    });

    document.getElementById("btn-test-hud").addEventListener("click", async () => {
      const res = await invokeCmd("test_hud_toast");
      showToast(res.message);
    });
    document.getElementById("btn-purge-standby").addEventListener("click", async () => {
      const res = await invokeCmd("purge_standby_now");
      showToast(res.message);
    });
    document.getElementById("btn-test-torrent").addEventListener("click", async () => {
      const res = await invokeCmd("test_torrent_connection");
      showToast(res.message);
    });
    document.getElementById("btn-refresh-discord").addEventListener("click", async () => {
      showToast("Загрузка базы игр Discord...");
      const res = await invokeCmd("refresh_discord_db");
      if (res.discord_stats) b.discord_stats = res.discord_stats;
      showToast(res.message);
      renderCurrentTab();
    });

    document.getElementById("btn-hotkey-rec").addEventListener("click", () => {
      state.isRecordingHotkey = !state.isRecordingHotkey;
      state.hotkeyHint = state.isRecordingHotkey
        ? "Нажмите комбинацию клавиш (Esc для отмены)"
        : "";
      renderCurrentTab();
    });
    document.getElementById("btn-hotkey-reset").addEventListener("click", async () => {
      state.isRecordingHotkey = false;
      state.hotkeyHint = "";
      cfg.GlobalHotkeyPreset = "Ctrl+Alt+G";
      cfg.GlobalHotkeyEnabled = true;
      await saveConfig(false);
      renderCurrentTab();
    });

    document.getElementById("btn-cfg-export").addEventListener("click", async () => {
      const res = await invokeCmd("export_config_dialog");
      if (res.message) showToast(res.message);
    });
    document.getElementById("btn-cfg-import").addEventListener("click", async () => {
      const res = await invokeCmd("import_config_dialog");
      if (res.config) {
        state.bootstrap = await invokeCmd("get_bootstrap_state");
        applyTheme(state.bootstrap.resolved_theme);
        renderCurrentTab();
      }
      if (res.message) showToast(res.message);
    });
    document.getElementById("btn-prof-export").addEventListener("click", async () => {
      const res = await invokeCmd("export_profiles_dialog");
      if (res.message) showToast(res.message);
    });
    document.getElementById("btn-prof-import").addEventListener("click", async () => {
      const res = await invokeCmd("import_profiles_dialog");
      if (res.config) {
        b.config = res.config;
        renderCurrentTab();
      }
      if (res.message) showToast(res.message);
    });
    document.getElementById("btn-cfg-folder").addEventListener("click", () => {
      invokeCmd("open_config_folder");
    });
    document.getElementById("btn-check-updates").addEventListener("click", async () => {
      if (state.updateChecking) return;
      state.updateChecking = true;
      renderCurrentTab();
      try {
        state.updateCheck = await invokeCmd("check_for_updates");
      } catch (err) {
        showToast(err?.message || String(err));
      } finally {
        state.updateChecking = false;
        if (state.tab === "settings") renderCurrentTab();
      }
    });
    document.getElementById("btn-open-release")?.addEventListener("click", async () => {
      if (state.updateCheck?.release_url) {
        await invokeCmd("open_release_url", { url: state.updateCheck.release_url });
      }
    });
    document.getElementById("btn-cfg-reset").addEventListener("click", async () => {
      state.bootstrap = await invokeCmd("reset_defaults");
      applyTheme(state.bootstrap.resolved_theme);
      showToast("Настройки сброшены по умолчанию");
      renderCurrentTab();
    });
  }

  function renderCurrentTab() {
    if (!state.bootstrap) return;
    renderChrome();
    const ws = document.getElementById("workspace");
    switch (state.tab) {
      case "overview":
        renderOverview(ws);
        break;
      case "games":
        renderGames(ws);
        break;
      case "rules":
        renderRules(ws);
        break;
      case "stats":
        renderStats(ws);
        break;
      case "settings":
        renderSettings(ws);
        break;
    }
  }

  function hasGameCustomSettings(ov) {
    if (!ov) return false;
    return (
      ov.DefaultAction != null ||
      ov.IsolateBackgroundCpuSets != null ||
      ov.BoostGamePriority != null ||
      ov.SwitchPowerPlan != null ||
      !!(ov.PowerPlanGuid && ov.PowerPlanGuid.trim()) ||
      ov.HighTimerResolution != null ||
      ov.SmartTrimEnabled != null ||
      ov.LowerBackgroundIoPriority != null ||
      ov.LowerBackgroundMemoryPriority != null ||
      ov.PrioritizeGameNetworkDscp != null ||
      ov.ThrottleBackgroundNetwork != null ||
      ov.NetworkThrottleLimitKbps != null ||
      ov.EnableDoNotDisturb != null ||
      ov.PauseWindowsUpdate != null ||
      ov.PauseWindowsSearch != null ||
      ov.WorkToGameFreeze != null ||
      ov.PauseBackgroundUpdaters != null ||
      ov.PingSpikeGuard != null ||
      ov.StutterBlame != null ||
      ov.PauseLiveWallpapers != null ||
      ov.StutterBlameAutoThrottle != null ||
      ov.FreezeHighVramBackground != null
    );
  }

  function triSelectHtml(id, val, globalBool) {
    const defLabel = `По умолчанию (${globalBool ? "Вкл" : "Выкл"})`;
    const cur = val === true ? "true" : val === false ? "false" : "";
    return `
      <select class="select-box" id="${id}">
        <option value="" ${cur === "" ? "selected" : ""}>${esc(defLabel)}</option>
        <option value="true" ${cur === "true" ? "selected" : ""}>Вкл</option>
        <option value="false" ${cur === "false" ? "selected" : ""}>Выкл</option>
      </select>
    `;
  }

  function readTriSelect(id) {
    const val = document.getElementById(id)?.value;
    if (val === "true") return true;
    if (val === "false") return false;
    return null;
  }

  function openProfileModal(gameId) {
    const b = state.bootstrap;
    if (!b || !gameId) return;
    const cfg = b.config;
    const allGames = [...(cfg.ManualGames || []), ...(b.discovered_games || [])];
    const game = allGames.find((g) => g.Id === gameId);
    if (!game) return;

    state.editingProfileGameId = gameId;
    const ov = (cfg.GameProfileOverrides || {})[gameId] || {
      Mode: (cfg.GameProfiles || {})[gameId] || "Default",
    };
    const plans = b.power_plans || [];
    const topoSummary = b.cpu_topology?.topology_summary || "авто";

    document.getElementById("profile-modal-title").textContent = `Профиль: ${game.Name}`;
    document.getElementById("profile-modal-sub").textContent =
      game.ExecutablePath || game.InstallDirectory || (game.ExecutableNames || []).join(", ");

    document.getElementById("profile-modal-body").innerHTML = `
      <div class="profile-form-grid">
        <div class="profile-row">
          <span>Режим профиля</span>
          <select class="select-box" id="pm-mode">
            <option value="Default" ${(ov.Mode || "Default") === "Default" ? "selected" : ""}>Обычный</option>
            <option value="Relaxed" ${ov.Mode === "Relaxed" ? "selected" : ""}>Комфорт</option>
            <option value="Competitive" ${ov.Mode === "Competitive" ? "selected" : ""}>Турнирный</option>
          </select>
        </div>
        <div class="profile-row">
          <span>Действие для фона по умолчанию</span>
          <select class="select-box" id="pm-default-action">
            <option value="">По умолчанию (${esc(ACTION_LABELS[cfg.DefaultAction] || cfg.DefaultAction)})</option>
            ${Object.entries(ACTION_LABELS)
              .map(
                ([k, lbl]) =>
                  `<option value="${k}" ${ov.DefaultAction === k ? "selected" : ""}>${esc(lbl)}</option>`
              )
              .join("")}
          </select>
        </div>
        <div class="profile-row">
          <span>Изолировать фон через CPU Sets (${esc(topoSummary)})</span>
          ${triSelectHtml("pm-cpu-sets", ov.IsolateBackgroundCpuSets, cfg.RestrictBackgroundCpuAffinity)}
        </div>
        <div class="profile-row">
          <span>Повышать приоритет процесса игры</span>
          ${triSelectHtml("pm-boost-prio", ov.BoostGamePriority, cfg.BoostActiveGamePriority)}
        </div>
        <div class="profile-row">
          <span>Переключать схему питания в игре</span>
          ${triSelectHtml("pm-power-plan-en", ov.SwitchPowerPlan, cfg.SwitchPowerPlanInGame)}
        </div>
        <div class="profile-row">
          <span>Схема питания для этой игры</span>
          <select class="select-box" id="pm-power-plan-guid">
            <option value="">По умолчанию (из общих настроек)</option>
            ${plans
              .map(
                (p) =>
                  `<option value="${esc(p.guid_string)}" ${(ov.PowerPlanGuid || "").toLowerCase() === p.guid_string.toLowerCase() ? "selected" : ""}>${esc(p.name)}</option>`
              )
              .join("")}
          </select>
        </div>
        <div class="profile-row">
          <span>Системный таймер 0.5 мс</span>
          ${triSelectHtml("pm-timer", ov.HighTimerResolution, cfg.HighTimerResolutionInGame)}
        </div>
        <div class="profile-row">
          <span>SmartTrim фоновой RAM</span>
          ${triSelectHtml("pm-smart-trim", ov.SmartTrimEnabled, cfg.SmartTrimEnabled)}
        </div>
        <div class="profile-row">
          <span>Снижать дисковый I/O приоритет фона</span>
          ${triSelectHtml("pm-io-prio", ov.LowerBackgroundIoPriority, cfg.LowerBackgroundIoPriority)}
        </div>
        <div class="profile-row">
          <span>Снижать Memory Priority фона</span>
          ${triSelectHtml("pm-mem-prio", ov.LowerBackgroundMemoryPriority, cfg.LowerBackgroundMemoryPriority)}
        </div>
        <div class="profile-row">
          <span>Приоритет сети игры (DSCP 46)</span>
          ${triSelectHtml("pm-dscp", ov.PrioritizeGameNetworkDscp, cfg.PrioritizeGameNetworkDscp)}
        </div>
        <div class="profile-row">
          <span>Ограничение скорости сети фона (QoS)</span>
          ${triSelectHtml("pm-net-throttle", ov.ThrottleBackgroundNetwork, cfg.ThrottleBackgroundNetworkInGame)}
        </div>
        <div class="profile-row">
          <span>Лимит скорости фона (КБ/с)</span>
          <select class="select-box" id="pm-net-kbps">
            <option value="">По умолчанию (${cfg.NetworkThrottleLimitKbps || 512} КБ/с)</option>
            ${[128, 256, 512, 1024, 2048, 5120]
              .map(
                (v) =>
                  `<option value="${v}" ${ov.NetworkThrottleLimitKbps === v ? "selected" : ""}>${v} КБ/с</option>`
              )
              .join("")}
          </select>
        </div>
        <div class="profile-row">
          <span>Режим «Не беспокоить» (DND)</span>
          ${triSelectHtml("pm-dnd", ov.EnableDoNotDisturb, cfg.EnableDoNotDisturbInGame)}
        </div>
        <div class="profile-row">
          <span>Пауза Windows Update</span>
          ${triSelectHtml("pm-wu", ov.PauseWindowsUpdate, cfg.PauseWindowsUpdateInGame)}
        </div>
        <div class="profile-row">
          <span>Пауза Windows Search</span>
          ${triSelectHtml("pm-wsearch", ov.PauseWindowsSearch, cfg.PauseWindowsSearchInGame)}
        </div>
        <div class="profile-row">
          <span>Work-to-Game Freeze (браузеры / IDE / Electron)</span>
          ${triSelectHtml("pm-work-freeze", ov.WorkToGameFreeze, cfg.WorkToGameFreezeEnabled)}
        </div>
        <div class="profile-row">
          <span>Пауза фоновых апдейтеров</span>
          ${triSelectHtml("pm-updaters", ov.PauseBackgroundUpdaters, cfg.PauseBackgroundUpdatersInGame)}
        </div>
        <div class="profile-row">
          <span>Live Ping-Spike Guard (ETW)</span>
          ${triSelectHtml("pm-ping-guard", ov.PingSpikeGuard, cfg.PingSpikeGuardEnabled)}
        </div>
        <div class="profile-row">
          <span>Live Stutter Blame Engine (ETW)</span>
          ${triSelectHtml("pm-stutter-blame", ov.StutterBlame, cfg.StutterBlameEnabled)}
        </div>
        <div class="profile-row">
          <span>Авто-реакция Stutter Blame</span>
          ${triSelectHtml("pm-stutter-auto", ov.StutterBlameAutoThrottle, cfg.StutterBlameAutoThrottle)}
        </div>
        <div class="profile-row">
          <span>Пауза живых обоев в игре</span>
          ${triSelectHtml("pm-wallpapers", ov.PauseLiveWallpapers, cfg.PauseLiveWallpapersInGame)}
        </div>
        <div class="profile-row">
          <span>Заморозка фона с высоким VRAM</span>
          ${triSelectHtml("pm-vram-freeze", ov.FreezeHighVramBackground, cfg.FreezeHighVramBackgroundInGame)}
        </div>
      </div>
    `;

    document.getElementById("profile-modal").classList.remove("hidden");
  }

  function closeProfileModal() {
    state.editingProfileGameId = null;
    document.getElementById("profile-modal").classList.add("hidden");
  }

  async function openProcessPicker(target) {
    state.pickerTarget = target;
    state.pickerSearch = "";
    document.getElementById("picker-title").textContent =
      target === "game" ? "Выберите процесс игры" : "Выберите процесс для правила";
    document.getElementById("picker-search").value = "";
    document.getElementById("picker-modal").classList.remove("hidden");
    state.pickerProcesses = await invokeCmd("get_running_processes", {
      forManualGame: target === "game",
    });
    renderPickerList();
    document.getElementById("picker-search").focus();
  }

  function renderPickerList() {
    const q = state.pickerSearch.trim().toLowerCase();
    const items = (state.pickerProcesses || []).filter(
      (p) =>
        !q ||
        (p.process_name || "").toLowerCase().includes(q) ||
        (p.executable_path || "").toLowerCase().includes(q)
    );
    const body = document.getElementById("picker-list");
    if (!items.length) {
      body.innerHTML = `<div class="empty-state">Подходящих процессов не найдено</div>`;
      return;
    }
    body.innerHTML =
      `<div class="grid-row header cols-picker"><div>Процесс</div><div>PID</div><div>RAM</div><div>Путь</div><div style="text-align:right;">Выбор</div></div>` +
      items
        .map(
          (p, idx) => `
        <div class="grid-row cols-picker">
          <div class="proc-name">${esc(p.process_name)}.exe</div>
          <div class="mono">${p.pid}</div>
          <div class="mono">${esc(formatMb(p.working_set_mb))}</div>
          <div class="proc-sub" style="margin-top:0;" title="${esc(p.executable_path || "")}">${esc(p.executable_path || "—")}</div>
          <div style="text-align:right;"><button class="btn-sm" data-pick-idx="${idx}">Выбрать</button></div>
        </div>
      `
        )
        .join("");

    body.querySelectorAll("[data-pick-idx]").forEach((btn) => {
      btn.addEventListener("click", async () => {
        const chosen = items[Number(btn.getAttribute("data-pick-idx"))];
        document.getElementById("picker-modal").classList.add("hidden");
        if (!chosen) return;
        if (state.pickerTarget === "game") {
          const path = chosen.executable_path || `${chosen.process_name}.exe`;
          const sync = await invokeCmd("add_manual_game_path", { exePath: path });
          state.bootstrap.config = sync.config;
          state.bootstrap.discovered_games = sync.discovered_games;
          state.bootstrap.gpu_preferences = sync.gpu_preferences;
          showToast(`Добавлена игра: ${chosen.process_name}`);
          renderCurrentTab();
        } else if (state.pickerTarget === "rule") {
          const inp = document.getElementById("rule-add-proc");
          if (inp) inp.value = chosen.process_name;
        }
      });
    });
  }

  function mapKeyEventToPreset(ev) {
    if (["Control", "Shift", "Alt", "Meta"].includes(ev.key)) return null;
    const parts = [];
    if (ev.ctrlKey) parts.push("Ctrl");
    if (ev.altKey) parts.push("Alt");
    if (ev.shiftKey) parts.push("Shift");
    if (!parts.length && !/^F([1-9]|1[0-2])$/i.test(ev.key) && ev.key !== "Insert") {
      return { error: "Добавьте Ctrl / Alt / Shift или нажмите F1–F12" };
    }
    let keyName = ev.key;
    if (keyName.length === 1) {
      keyName = keyName.toUpperCase();
    } else if (keyName.startsWith("Arrow")) {
      keyName = keyName.slice(5);
    } else if (keyName === " ") {
      keyName = "Space";
    }
    parts.push(keyName);
    return { preset: parts.join("+") };
  }

  async function init() {
    // Nav clicks
    document.querySelectorAll("#rail-nav .rail-btn").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.tab = btn.dataset.tab;
        renderCurrentTab();
      });
    });

    // Window controls
    document.getElementById("btn-win-min").addEventListener("click", () => {
      invokeCmd("request_window_minimize");
    });
    document.getElementById("btn-win-max").addEventListener("click", () => {
      tauri?.window?.getCurrentWindow()?.toggleMaximize();
    });
    document.getElementById("btn-win-close").addEventListener("click", () => {
      invokeCmd("request_window_close");
    });

    // Log drawer
    document.getElementById("btn-toggle-logs").addEventListener("click", () => {
      state.logsOpen = !state.logsOpen;
      document.getElementById("log-drawer").classList.toggle("hidden", !state.logsOpen);
      renderChrome();
    });
    document.getElementById("btn-close-logs").addEventListener("click", () => {
      state.logsOpen = false;
      document.getElementById("log-drawer").classList.add("hidden");
      renderChrome();
    });
    document.getElementById("log-search-input").addEventListener("input", (e) => {
      state.logSearch = e.target.value;
      renderLogsDrawer();
    });

    // Modal picker
    document.getElementById("btn-picker-close").addEventListener("click", () => {
      document.getElementById("picker-modal").classList.add("hidden");
    });
    document.getElementById("picker-search").addEventListener("input", (e) => {
      state.pickerSearch = e.target.value;
      renderPickerList();
    });

    // Per-game profile modal
    document.getElementById("btn-profile-close").addEventListener("click", closeProfileModal);
    document.getElementById("btn-profile-rules").addEventListener("click", () => {
      const gid = state.editingProfileGameId;
      closeProfileModal();
      if (gid) {
        state.rulesScopeGameId = gid;
        state.tab = "rules";
        renderCurrentTab();
      }
    });
    document.getElementById("btn-profile-reset").addEventListener("click", async () => {
      const gid = state.editingProfileGameId;
      if (!gid) return;
      state.bootstrap.config = await invokeCmd("set_game_profile_override", {
        id: gid,
        profileOverride: { Mode: "Default" },
      });
      closeProfileModal();
      showToast("Профиль игры сброшен к общим настройкам");
      renderCurrentTab();
    });
    document.getElementById("btn-profile-save").addEventListener("click", async () => {
      const gid = state.editingProfileGameId;
      if (!gid) return;
      const netKbpsRaw = document.getElementById("pm-net-kbps")?.value;
      const guidRaw = document.getElementById("pm-power-plan-guid")?.value;
      const defActionRaw = document.getElementById("pm-default-action")?.value;
      const overridePayload = {
        Mode: document.getElementById("pm-mode")?.value || "Default",
        DefaultAction: defActionRaw || null,
        IsolateBackgroundCpuSets: readTriSelect("pm-cpu-sets"),
        BoostGamePriority: readTriSelect("pm-boost-prio"),
        SwitchPowerPlan: readTriSelect("pm-power-plan-en"),
        PowerPlanGuid: guidRaw || null,
        HighTimerResolution: readTriSelect("pm-timer"),
        SmartTrimEnabled: readTriSelect("pm-smart-trim"),
        LowerBackgroundIoPriority: readTriSelect("pm-io-prio"),
        LowerBackgroundMemoryPriority: readTriSelect("pm-mem-prio"),
        PrioritizeGameNetworkDscp: readTriSelect("pm-dscp"),
        ThrottleBackgroundNetwork: readTriSelect("pm-net-throttle"),
        NetworkThrottleLimitKbps: netKbpsRaw ? Number(netKbpsRaw) : null,
        EnableDoNotDisturb: readTriSelect("pm-dnd"),
        PauseWindowsUpdate: readTriSelect("pm-wu"),
        PauseWindowsSearch: readTriSelect("pm-wsearch"),
        WorkToGameFreeze: readTriSelect("pm-work-freeze"),
        PauseBackgroundUpdaters: readTriSelect("pm-updaters"),
        PingSpikeGuard: readTriSelect("pm-ping-guard"),
        StutterBlame: readTriSelect("pm-stutter-blame"),
        PauseLiveWallpapers: readTriSelect("pm-wallpapers"),
        StutterBlameAutoThrottle: readTriSelect("pm-stutter-auto"),
        FreezeHighVramBackground: readTriSelect("pm-vram-freeze"),
      };
      state.bootstrap.config = await invokeCmd("set_game_profile_override", {
        id: gid,
        profileOverride: overridePayload,
      });
      closeProfileModal();
      showToast("Индивидуальный профиль игры сохранён");
      renderCurrentTab();
    });

    // Global key handler (hotkey capture + Escape modal close)
    window.addEventListener("keydown", async (ev) => {
      if (state.isRecordingHotkey) {
        ev.preventDefault();
        if (ev.key === "Escape" && !ev.ctrlKey && !ev.altKey && !ev.shiftKey) {
          state.isRecordingHotkey = false;
          state.hotkeyHint = "";
          renderCurrentTab();
          return;
        }
        const parsed = mapKeyEventToPreset(ev);
        if (!parsed) return;
        if (parsed.error) {
          state.hotkeyHint = parsed.error;
          renderCurrentTab();
          return;
        }
        const valid = await invokeCmd("validate_hotkey", { preset: parsed.preset });
        if (!valid) {
          state.hotkeyHint = `Клавиша ${parsed.preset} не поддерживается`;
          renderCurrentTab();
          return;
        }
        state.isRecordingHotkey = false;
        state.hotkeyHint = "";
        const cfg = state.bootstrap.config;
        cfg.GlobalHotkeyPreset = parsed.preset;
        cfg.GlobalHotkeyEnabled = true;
        const payload = await invokeCmd("update_config", { config: cfg, reEvaluate: false });
        state.bootstrap.config = payload.config;
        state.bootstrap.hotkey_ok = payload.hotkey_ok;
        renderCurrentTab();
        return;
      }

      if (ev.key === "Escape") {
        document.getElementById("picker-modal").classList.add("hidden");
        closeProfileModal();
      }
    });

    state.bootstrap = await invokeCmd("get_bootstrap_state");
    applyTheme(state.bootstrap.resolved_theme);
    renderCurrentTab();

    // Tauri live background events
    await listenEvt("monitor-snapshot", (snap) => {
      if (!state.bootstrap) return;
      state.bootstrap.snapshot = snap;
      renderChrome();
      if (state.tab === "overview") {
        patchOverviewDynamic();
      }
    });

    await listenEvt("config-updated", (cfg) => {
      if (!state.bootstrap) return;
      state.bootstrap.config = cfg;
      if (state.tab === "overview") {
        patchOverviewDynamic();
        renderChrome();
      } else if (state.tab !== "settings") {
        renderCurrentTab();
      } else {
        renderChrome();
      }
    });

    await listenEvt("games-updated", (payload) => {
      if (!state.bootstrap) return;
      state.bootstrap.config = payload.config;
      state.bootstrap.discovered_games = payload.discovered_games;
      state.bootstrap.gpu_preferences = payload.gpu_preferences;
      if (state.tab === "games") renderCurrentTab();
    });

    await listenEvt("sessions-updated", (sessions) => {
      if (!state.bootstrap) return;
      state.bootstrap.sessions = sessions;
      if (state.tab === "stats") renderCurrentTab();
    });

    await listenEvt("discord-stats-updated", (stats) => {
      if (!state.bootstrap) return;
      state.bootstrap.discord_stats = stats;
      if (state.tab === "settings") renderCurrentTab();
    });
  }

  window.__GAMEFOCUS_SWITCH_TAB__ = (tab) => {
    state.tab = tab;
    renderCurrentTab();
  };

  init().catch((err) => {
    document.getElementById("workspace").innerHTML = `<div class="empty-state">Ошибка запуска интерфейса: ${esc(err?.message || err)}</div>`;
  });
})();
