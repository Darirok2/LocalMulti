(() => {
  "use strict";

  const tauriCore = window.__TAURI__?.core || null;
  const tauriEvent = window.__TAURI__?.event || null;
  const invoke = tauriCore ? tauriCore.invoke : async () => { throw new Error("Tauri API unavailable"); };
  const listen = tauriEvent ? tauriEvent.listen : async () => () => {};
  const WEB_JOIN_BASE_URL = "https://darirok2.github.io/LocalMulti/join/#";

  const PRESET_PALETTES = {
    "1A_electric_cobalt": {
      label: "1A Electric Cobalt",
      bg: "#0B0E14",
      surface: "#131822",
      border: "#232D42",
      text: "#E6EAF0",
      accent: "#3B82F6",
      ok: "#22C55E",
    },
    "1B_cyber_cyan": {
      label: "1B Cyber Cyan",
      bg: "#0A0F12",
      surface: "#111A20",
      border: "#1E303D",
      text: "#E2F1F5",
      accent: "#06B6D4",
      ok: "#10B981",
    },
    "1C_signal_amber": {
      label: "1C Signal Amber",
      bg: "#0E0D0C",
      surface: "#181614",
      border: "#302A24",
      text: "#F2EFEA",
      accent: "#F59E0B",
      ok: "#22C55E",
    },
  };

  let state = null;
  let adapters = [];
  let portholeStatus = null;
  let bridgesStatus = null;
  let uiSettings = {
    uiMode: "simple",
    themePreset: "1A_electric_cobalt",
    customPalette: { ...PRESET_PALETTES["1A_electric_cobalt"] },
    minimizeToTray: true,
    checkUpdatesOnStart: true,
    lastSession: null,
    modProfiles: {},
    customSaveDirs: {},
    hostTransport: "iroh",
    hostAdapterIp: "",
    tunnelRelayUrls: [],
    externalOverlayEnabled: true,
    overlayHotkey: "shift_tab_and_alt_l",
    overlayToastCorner: "bottom-right",
    autoBackupOnExit: true,
    asyncCoopRelay: false,
    customCovers: {},
  };
  let draftSettings = null;
  let updateResult = {
    currentVersion: "1.0.0",
    latestVersion: null,
    updateAvailable: false,
    releaseUrl: null,
    error: null,
  };

  let currentView = "library"; // "library" | "game"
  let selectedGameId = null;
  let activeTab = "lobby"; // "lobby" | "mods" | "diag"
  let activeSettingsTab = "appearance"; // "appearance" | "tray" | "network"
  let modLibraryDir = "";
  let currentInviteCode = "";
  let currentSaveStatus = null;
  let currentSaveSlots = { activeSlotId: "default", slots: [] };
  let playHistory = { gameStats: {}, sessions: [], friends: [] };
  let workshopSyncState = { ready: 0, total: 0, downloading: false, currentTitle: "" };
  let localPeerReady = false;
  let lastAutoJoinedSyncNonce = 0;
  let lastAutoJoinedLobbyId = "";
  let lastInvitePayloadKey = "";
  let inviteEncodeSeq = 0;
  let isJoiningCode = false;
  let isLaunchingGame = false;
  let isSyncingMods = false;
  let isLeavingRoom = false;
  let lastLaunchModeGameId = null;
  // Simple Mode Steam launch choice per game: "steam" (online, license) or "bridge" (offline LAN).
  const simpleSteamLaunchChoices = new Map();
  let lastShownSessionError = "";
  let prevSessionStatus = null;
  let isDownloadingBridge = false;
  let isBusyOverlayVisible = false;
  let photonStatus = null;
  let runningGameStatus = { gameId: null, running: false, pid: null };
  let isCheckingRunningGame = false;

  function clampInt(raw, min, max, fallback) {
    const n = Number.parseInt(String(raw ?? ""), 10);
    if (!Number.isInteger(n)) return fallback;
    return Math.max(min, Math.min(max, n));
  }

  function clampPort(raw, fallback) {
    return clampInt(raw, 1024, 65535, fallback);
  }

  const artworkCache = new Map();

  const el = {
    backToLibBtn: document.getElementById("backToLibBtn"),
    instanceBadge: document.getElementById("instanceBadge"),
    modeSimpleBtn: document.getElementById("modeSimpleBtn"),
    modeProBtn: document.getElementById("modeProBtn"),
    simplePlayerNameInput: document.getElementById("simplePlayerNameInput"),
    quickInviteBar: document.getElementById("quickInviteBar"),
    quickInviteInput: document.getElementById("quickInviteInput"),
    quickInviteJoinBtn: document.getElementById("quickInviteJoinBtn"),

    playerNameInput: document.getElementById("playerNameInput"),
    adapterSelect: document.getElementById("adapterSelect"),
    sgTransportList: document.getElementById("sgTransportList"),
    sgTransportHint: document.getElementById("sgTransportHint"),
    proTransportList: document.getElementById("proTransportList"),
    proTransportHint: document.getElementById("proTransportHint"),
    loopbackCheck: document.getElementById("loopbackCheck"),
    spawnSecondBtn: document.getElementById("spawnSecondBtn"),
    portholePill: document.getElementById("portholePill"),
    portholeStatusText: document.getElementById("portholeStatusText"),
    daemonStatusPill: document.getElementById("daemonStatusPill"),
    daemonStatusText: document.getElementById("daemonStatusText"),
    settingsBtn: document.getElementById("settingsBtn"),
    updateBadgeDot: document.getElementById("updateBadgeDot"),
    updateBadgePill: document.getElementById("updateBadgePill"),

    statusDiscoveryPort: document.getElementById("statusDiscoveryPort"),
    statusModLib: document.getElementById("statusModLib"),
    sbTrayStatus: document.getElementById("sbTrayStatus"),

    errorBanner: document.getElementById("errorBanner"),
    infoBanner: document.getElementById("infoBanner"),
    busyOverlay: document.getElementById("busyOverlay"),
    busyOverlayTitle: document.getElementById("busyOverlayTitle"),
    busyOverlayDetail: document.getElementById("busyOverlayDetail"),
    portholeTunnelBar: document.getElementById("portholeTunnelBar"),
    ptBarStatusText: document.getElementById("ptBarStatusText"),
    ptBarCodeChip: document.getElementById("ptBarCodeChip"),
    ptBarCopyBtn: document.getElementById("ptBarCopyBtn"),
    ptBarJoinBtn: document.getElementById("ptBarJoinBtn"),
    ptBarCloseBtn: document.getElementById("ptBarCloseBtn"),
    crashGuardBanner: document.getElementById("crashGuardBanner"),
    crashGuardTitle: document.getElementById("crashGuardTitle"),
    crashGuardSummary: document.getElementById("crashGuardSummary"),
    crashGuardDetails: document.getElementById("crashGuardDetails"),
    crashGuardLogPre: document.getElementById("crashGuardLogPre"),
    crashLaunchVanillaBtn: document.getElementById("crashLaunchVanillaBtn"),
    crashExportBundleBtn: document.getElementById("crashExportBundleBtn"),
    crashRestoreSaveBtn: document.getElementById("crashRestoreSaveBtn"),
    crashDismissBtn: document.getElementById("crashDismissBtn"),

    libraryView: document.getElementById("libraryView"),
    libraryStats: document.getElementById("libraryStats"),
    librarySearchInput: document.getElementById("librarySearchInput"),
    openHistoryBtn: document.getElementById("openHistoryBtn"),
    autoDiscoverBtn: document.getElementById("autoDiscoverBtn"),
    addSingleGameBtn: document.getElementById("addSingleGameBtn"),
    libraryScanBtn: document.getElementById("libraryScanBtn"),
    libRepeatBar: document.getElementById("libRepeatBar"),
    libRepeatTitle: document.getElementById("libRepeatTitle"),
    libRepeatSub: document.getElementById("libRepeatSub"),
    libRepeatBtn: document.getElementById("libRepeatBtn"),
    libRepeatOpenHistoryBtn: document.getElementById("libRepeatOpenHistoryBtn"),
    libLanRoomsBanner: document.getElementById("libLanRoomsBanner"),
    libLanRoomsCount: document.getElementById("libLanRoomsCount"),
    libLanRoomsList: document.getElementById("libLanRoomsList"),
    gamesGrid: document.getElementById("gamesGrid"),
    emptyLibraryHint: document.getElementById("emptyLibraryHint"),
    emptyAutoDiscoverBtn: document.getElementById("emptyAutoDiscoverBtn"),
    emptyScanBtn: document.getElementById("emptyScanBtn"),

    gameView: document.getElementById("gameView"),

    // Simple Mode Game View (Variant B)
    sgCoverImg: document.getElementById("sgCoverImg"),
    sgQuickCoverBtn: document.getElementById("sgQuickCoverBtn"),
    sgTitle: document.getElementById("sgTitle"),
    sgModeBadge: document.getElementById("sgModeBadge"),
    sgAntiCheatBadge: document.getElementById("sgAntiCheatBadge"),
    sgTechBadges: document.getElementById("sgTechBadges"),
    sgLaunchBtn: document.getElementById("sgLaunchBtn"),
    sgSteamLaunchBlock: document.getElementById("sgSteamLaunchBlock"),
    sgSteamOnlineBtn: document.getElementById("sgSteamOnlineBtn"),
    sgSteamLanBtn: document.getElementById("sgSteamLanBtn"),
    sgSteamLaunchNote: document.getElementById("sgSteamLaunchNote"),
    sgMoreBtn: document.getElementById("sgMoreBtn"),
    sgMoreMenu: document.getElementById("sgMoreMenu"),
    sgRescanBtn: document.getElementById("sgRescanBtn"),
    sgUploadCoverBtn: document.getElementById("sgUploadCoverBtn"),
    sgClearCoverBtn: document.getElementById("sgClearCoverBtn"),
    sgOpenFolderBtn: document.getElementById("sgOpenFolderBtn"),
    sgRemoveBtn: document.getElementById("sgRemoveBtn"),
    sgAddModBtn: document.getElementById("sgAddModBtn"),
    sgProfileVanillaBtn: document.getElementById("sgProfileVanillaBtn"),
    sgProfileCoopBtn: document.getElementById("sgProfileCoopBtn"),
    sgModsStatusText: document.getElementById("sgModsStatusText"),
    sgPickSaveBtn: document.getElementById("sgPickSaveBtn"),
    sgSaveSlotSelect: document.getElementById("sgSaveSlotSelect"),
    sgNewSlotBtn: document.getElementById("sgNewSlotBtn"),
    sgDelSlotBtn: document.getElementById("sgDelSlotBtn"),
    sgNewSlotForm: document.getElementById("sgNewSlotForm"),
    sgNewSlotNameInput: document.getElementById("sgNewSlotNameInput"),
    sgNewSlotCreateConfirmBtn: document.getElementById("sgNewSlotCreateConfirmBtn"),
    sgNewSlotCreateCancelBtn: document.getElementById("sgNewSlotCreateCancelBtn"),
    sgSaveTime: document.getElementById("sgSaveTime"),
    sgSaveBtn: document.getElementById("sgSaveBtn"),
    sgRestoreBtn: document.getElementById("sgRestoreBtn"),
    chkAsyncCoopRelay: document.getElementById("chkAsyncCoopRelay"),

    sgStepRoom: document.getElementById("sgStepRoom"),
    sgStepRoomText: document.getElementById("sgStepRoomText"),
    sgStepMods: document.getElementById("sgStepMods"),
    sgStepModsText: document.getElementById("sgStepModsText"),
    sgStepPlay: document.getElementById("sgStepPlay"),

    sgIdleCard: document.getElementById("sgIdleCard"),
    sgRoomNameInput: document.getElementById("sgRoomNameInput"),
    sgHostBtn: document.getElementById("sgHostBtn"),
    sgJoinCodeInput: document.getElementById("sgJoinCodeInput"),
    sgJoinCodeBtn: document.getElementById("sgJoinCodeBtn"),
    sgRefreshLanBtn: document.getElementById("sgRefreshLanBtn"),
    sgLanRoomsList: document.getElementById("sgLanRoomsList"),

    sgActiveCard: document.getElementById("sgActiveCard"),
    sgActiveRoomName: document.getElementById("sgActiveRoomName"),
    sgActiveSubInfo: document.getElementById("sgActiveSubInfo"),
    sgActiveRoleBadge: document.getElementById("sgActiveRoleBadge"),
    sgInviteCodeText: document.getElementById("sgInviteCodeText"),
    sgCopyLinkBtn: document.getElementById("sgCopyLinkBtn"),
    sgCopyInviteBtn: document.getElementById("sgCopyInviteBtn"),
    sgShareSaveBtn: document.getElementById("sgShareSaveBtn"),
    sgLeaveCloseBtn: document.getElementById("sgLeaveCloseBtn"),
    sgReconnectBanner: document.getElementById("sgReconnectBanner"),
    sgReconnectBannerText: document.getElementById("sgReconnectBannerText"),
    sgSharedSaveBanner: document.getElementById("sgSharedSaveBanner"),
    sgSharedSaveText: document.getElementById("sgSharedSaveText"),
    sgAcceptSaveBtn: document.getElementById("sgAcceptSaveBtn"),
    sgSharedBridgeBanner: document.getElementById("sgSharedBridgeBanner"),
    sgSharedBridgeText: document.getElementById("sgSharedBridgeText"),
    sgAcceptBridgeBtn: document.getElementById("sgAcceptBridgeBtn"),
    sgHostLobbyBanner: document.getElementById("sgHostLobbyBanner"),
    sgHostLobbyText: document.getElementById("sgHostLobbyText"),
    sgJoinHostLobbyBtn: document.getElementById("sgJoinHostLobbyBtn"),
    sgActiveHint: document.getElementById("sgActiveHint"),

    sgPeersCard: document.getElementById("sgPeersCard"),
    sgPeersCount: document.getElementById("sgPeersCount"),
    sgPeersCompatBadge: document.getElementById("sgPeersCompatBadge"),
    sgReadyBtn: document.getElementById("sgReadyBtn"),
    sgAutoJoinWrap: document.getElementById("sgAutoJoinWrap"),
    chkAutoJoinLobby: document.getElementById("chkAutoJoinLobby"),
    sgSyncStartBtn: document.getElementById("sgSyncStartBtn"),
    sgSyncBanner: document.getElementById("sgSyncBanner"),
    sgSyncBannerText: document.getElementById("sgSyncBannerText"),
    sgSyncModsBtn: document.getElementById("sgSyncModsBtn"),
    sgPeersGrid: document.getElementById("sgPeersGrid"),
    historyModal: document.getElementById("historyModal"),
    closeHistoryModalBtn: document.getElementById("closeHistoryModalBtn"),
    histTabSessionsBtn: document.getElementById("histTabSessionsBtn"),
    histTabFriendsBtn: document.getElementById("histTabFriendsBtn"),
    clearHistoryBtn: document.getElementById("clearHistoryBtn"),
    histPaneSessions: document.getElementById("histPaneSessions"),
    histPaneFriends: document.getElementById("histPaneFriends"),
    sgChatCard: document.getElementById("sgChatCard"),
    sgChatList: document.getElementById("sgChatList"),
    sgChatForm: document.getElementById("sgChatForm"),
    sgChatInput: document.getElementById("sgChatInput"),
    sgChatSendBtn: document.getElementById("sgChatSendBtn"),
    sgShareConfigBtn: document.getElementById("sgShareConfigBtn"),
    sgAchievementsBtn: document.getElementById("sgAchievementsBtn"),
    sgAchievementsBadge: document.getElementById("sgAchievementsBadge"),
    achievementsModal: document.getElementById("achievementsModal"),
    achModalTitle: document.getElementById("achModalTitle"),
    achModalCountBadge: document.getElementById("achModalCountBadge"),
    achModalProgressFill: document.getElementById("achModalProgressFill"),
    achModalList: document.getElementById("achModalList"),
    closeAchModalBtn: document.getElementById("closeAchModalBtn"),

    sgLastSessionText: document.getElementById("sgLastSessionText"),
    sgReconnectBtn: document.getElementById("sgReconnectBtn"),
    sgQuickJoinCodeInput: document.getElementById("sgQuickJoinCodeInput"),
    sgQuickJoinCodeBtn: document.getElementById("sgQuickJoinCodeBtn"),

    // Pro Mode Game View
    heroBgImg: document.getElementById("heroBgImg"),
    heroLogoImg: document.getElementById("heroLogoImg"),
    heroTitle: document.getElementById("heroTitle"),
    heroEngineBadge: document.getElementById("heroEngineBadge"),
    heroAppIdBadge: document.getElementById("heroAppIdBadge"),
    heroStackBadge: document.getElementById("heroStackBadge"),
    heroAntiCheatBadge: document.getElementById("heroAntiCheatBadge"),
    heroModeLine: document.getElementById("heroModeLine"),
    launchModeSelect: document.getElementById("launchModeSelect"),
    launchGameBtn: document.getElementById("launchGameBtn"),
    rescanGameBtn: document.getElementById("rescanGameBtn"),
    removeGameBtn: document.getElementById("removeGameBtn"),

    tabBtnLobby: document.getElementById("tabBtnLobby"),
    tabBtnMods: document.getElementById("tabBtnMods"),
    tabBtnDiag: document.getElementById("tabBtnDiag"),
    tabModsCount: document.getElementById("tabModsCount"),
    tabLobby: document.getElementById("tabLobby"),
    tabMods: document.getElementById("tabMods"),
    tabDiag: document.getElementById("tabDiag"),

    sessionIdleView: document.getElementById("sessionIdleView"),
    sessionActiveView: document.getElementById("sessionActiveView"),
    roomNameInput: document.getElementById("roomNameInput"),
    maxPlayersInput: document.getElementById("maxPlayersInput"),
    sessionPortInput: document.getElementById("sessionPortInput"),
    gamePortInput: document.getElementById("gamePortInput"),
    hostRoomBtn: document.getElementById("hostRoomBtn"),
    refreshRoomsBtn: document.getElementById("refreshRoomsBtn"),
    roomsTableBody: document.getElementById("roomsTableBody"),
    noRoomsHint: document.getElementById("noRoomsHint"),
    directIpInput: document.getElementById("directIpInput"),
    directJoinBtn: document.getElementById("directJoinBtn"),
    portholeCodeInput: document.getElementById("portholeCodeInput"),
    portholeJoinBtn: document.getElementById("portholeJoinBtn"),

    activeRoomName: document.getElementById("activeRoomName"),
    activeRoleBadge: document.getElementById("activeRoleBadge"),
    activeRoomAddr: document.getElementById("activeRoomAddr"),
    copyAddrBtn: document.getElementById("copyAddrBtn"),
    copyLinkBtnPro: document.getElementById("copyLinkBtnPro"),
    copyInviteBtnPro: document.getElementById("copyInviteBtnPro"),
    shareSaveBtnPro: document.getElementById("shareSaveBtnPro"),
    portholeExposeBtn: document.getElementById("portholeExposeBtn"),
    portholeStopBtn: document.getElementById("portholeStopBtn"),
    leaveOrCloseBtn: document.getElementById("leaveOrCloseBtn"),
    reconnectBannerPro: document.getElementById("reconnectBannerPro"),
    reconnectBannerTextPro: document.getElementById("reconnectBannerTextPro"),
    sharedSaveBannerPro: document.getElementById("sharedSaveBannerPro"),
    sharedSaveTextPro: document.getElementById("sharedSaveTextPro"),
    acceptSaveBtnPro: document.getElementById("acceptSaveBtnPro"),
    sharedBridgeBannerPro: document.getElementById("sharedBridgeBannerPro"),
    sharedBridgeTextPro: document.getElementById("sharedBridgeTextPro"),
    acceptBridgeBtnPro: document.getElementById("acceptBridgeBtnPro"),
    hostLobbyBannerPro: document.getElementById("hostLobbyBannerPro"),
    hostLobbyTextPro: document.getElementById("hostLobbyTextPro"),
    joinHostLobbyBtnPro: document.getElementById("joinHostLobbyBtnPro"),
    portholeShareBanner: document.getElementById("portholeShareBanner"),
    portholeShareCodeText: document.getElementById("portholeShareCodeText"),
    copyPortholeCodeBtn: document.getElementById("copyPortholeCodeBtn"),
    modDiffBanner: document.getElementById("modDiffBanner"),
    modDiffText: document.getElementById("modDiffText"),
    syncModsBtn: document.getElementById("syncModsBtn"),
    peersCount: document.getElementById("peersCount"),
    peersTableBody: document.getElementById("peersTableBody"),

    modLibPathText: document.getElementById("modLibPathText"),
    importModBtn: document.getElementById("importModBtn"),
    openModLibBtn: document.getElementById("openModLibBtn"),
    modsTableBody: document.getElementById("modsTableBody"),
    noModsHint: document.getElementById("noModsHint"),

    diagDir: document.getElementById("diagDir"),
    diagExe: document.getElementById("diagExe"),
    diagEngine: document.getElementById("diagEngine"),
    diagAppId: document.getElementById("diagAppId"),
    diagStack: document.getElementById("diagStack"),
    diagAntiCheat: document.getElementById("diagAntiCheat"),
    diagManifestHash: document.getElementById("diagManifestHash"),
    diagBridgeDll: document.getElementById("diagBridgeDll"),
    diagSteamBridgeDir: document.getElementById("diagSteamBridgeDir"),
    diagEosBridgeDir: document.getElementById("diagEosBridgeDir"),
    diagPhotonStatus: document.getElementById("diagPhotonStatus"),
    diagBepInExDir: document.getElementById("diagBepInExDir"),
    diagPortholePath: document.getElementById("diagPortholePath"),
    steamOverlayCheck: document.getElementById("steamOverlayCheck"),
    offlineCloudPatchCheck: document.getElementById("offlineCloudPatchCheck"),
    installSteamBridgeBtn: document.getElementById("installSteamBridgeBtn"),
    installBepInExBtn: document.getElementById("installBepInExBtn"),
    runNetDiagBtn: document.getElementById("runNetDiagBtn"),
    diagNetWrap: document.getElementById("diagNetWrap"),
    diagNetSummary: document.getElementById("diagNetSummary"),
    diagNetList: document.getElementById("diagNetList"),
    importSteamBridgeBtn: document.getElementById("importSteamBridgeBtn"),
    importEosBridgeBtn: document.getElementById("importEosBridgeBtn"),
    importBepInExBtn: document.getElementById("importBepInExBtn"),
    openSteamBridgeBtn: document.getElementById("openSteamBridgeBtn"),
    openPortholeGuiBtn: document.getElementById("openPortholeGuiBtn"),
    pickPortholeBtn: document.getElementById("pickPortholeBtn"),
    readBridgeLogBtn: document.getElementById("readBridgeLogBtn"),
    exportDiagBundleBtn: document.getElementById("exportDiagBundleBtn"),
    clearRuntimeCacheBtn: document.getElementById("clearRuntimeCacheBtn"),
    diagFirewallBtn: document.getElementById("diagFirewallBtn"),
    clearLogBtn: document.getElementById("clearLogBtn"),
    logOutput: document.getElementById("logOutput"),

    // Settings Modal
    settingsModal: document.getElementById("settingsModal"),
    settingsModalVersion: document.getElementById("settingsModalVersion"),
    closeSettingsBtn: document.getElementById("closeSettingsBtn"),
    setNavAppearance: document.getElementById("setNavAppearance"),
    setNavTray: document.getElementById("setNavTray"),
    setNavNetwork: document.getElementById("setNavNetwork"),
    settingsUpdatePill: document.getElementById("settingsUpdatePill"),
    setTabAppearance: document.getElementById("setTabAppearance"),
    setTabTray: document.getElementById("setTabTray"),
    setTabNetwork: document.getElementById("setTabNetwork"),

    setModeSimpleCard: document.getElementById("setModeSimpleCard"),
    setModeProCard: document.getElementById("setModeProCard"),
    setModeSimpleBadge: document.getElementById("setModeSimpleBadge"),
    setModeProBadge: document.getElementById("setModeProBadge"),

    presetCards: [
      document.getElementById("presetBtn1A"),
      document.getElementById("presetBtn1B"),
      document.getElementById("presetBtn1C"),
      document.getElementById("presetBtnCustom"),
    ],
    customDotBg: document.getElementById("customDotBg"),
    customDotSf: document.getElementById("customDotSf"),
    customDotAc: document.getElementById("customDotAc"),

    palBgColor: document.getElementById("palBgColor"),
    palBgHex: document.getElementById("palBgHex"),
    palSurfaceColor: document.getElementById("palSurfaceColor"),
    palSurfaceHex: document.getElementById("palSurfaceHex"),
    palBorderColor: document.getElementById("palBorderColor"),
    palBorderHex: document.getElementById("palBorderHex"),
    palTextColor: document.getElementById("palTextColor"),
    palTextHex: document.getElementById("palTextHex"),
    palAccentColor: document.getElementById("palAccentColor"),
    palAccentHex: document.getElementById("palAccentHex"),
    palOkColor: document.getElementById("palOkColor"),
    palOkHex: document.getElementById("palOkHex"),

    palettePreviewBox: document.getElementById("palettePreviewBox"),
    paletteContrastBadge: document.getElementById("paletteContrastBadge"),
    lpReadabilityBadge: document.getElementById("lpReadabilityBadge"),
    paletteImportRow: document.getElementById("paletteImportRow"),
    paletteImportInput: document.getElementById("paletteImportInput"),
    applyPaletteImportBtn: document.getElementById("applyPaletteImportBtn"),

    chkMinimizeToTray: document.getElementById("chkMinimizeToTray"),
    chkCheckUpdatesOnStart: document.getElementById("chkCheckUpdatesOnStart"),
    chkExternalOverlayEnabled: document.getElementById("chkExternalOverlayEnabled"),
    selOverlayHotkey: document.getElementById("selOverlayHotkey"),
    selOverlayToastCorner: document.getElementById("selOverlayToastCorner"),
    openOverlayNowBtn: document.getElementById("openOverlayNowBtn"),
    testOverlayToastBtn: document.getElementById("testOverlayToastBtn"),
    settingsUpdateStatusText: document.getElementById("settingsUpdateStatusText"),
    checkUpdatesNowBtn: document.getElementById("checkUpdatesNowBtn"),
    installUpdateNowBtn: document.getElementById("installUpdateNowBtn"),
    openReleasePageBtn: document.getElementById("openReleasePageBtn"),
    updateProgressText: document.getElementById("updateProgressText"),
    fwRulesList: document.getElementById("fwRulesList"),
    fwAddRulesBtn: document.getElementById("fwAddRulesBtn"),
    fwCheckRulesBtn: document.getElementById("fwCheckRulesBtn"),
    fwOpenSettingsBtn: document.getElementById("fwOpenSettingsBtn"),
    fwStatusText: document.getElementById("fwStatusText"),

    setNetBridgeDll: document.getElementById("setNetBridgeDll"),
    setNetSteam: document.getElementById("setNetSteam"),
    setNetEos: document.getElementById("setNetEos"),
    setNetPhoton: document.getElementById("setNetPhoton"),
    setImportEosBridgeBtn: document.getElementById("setImportEosBridgeBtn"),
    setNetBepInEx: document.getElementById("setNetBepInEx"),
    setNetIroh: document.getElementById("setNetIroh"),
    setNetPorthole: document.getElementById("setNetPorthole"),
    setInstallPortholeBtn: document.getElementById("setInstallPortholeBtn"),
    tunnelRelayUrlsInput: document.getElementById("tunnelRelayUrlsInput"),
    saveTunnelRelaysBtn: document.getElementById("saveTunnelRelaysBtn"),
    clipboardInviteBanner: document.getElementById("clipboardInviteBanner"),
    clipboardInviteText: document.getElementById("clipboardInviteText"),
    clipboardInviteJoinBtn: document.getElementById("clipboardInviteJoinBtn"),
    clipboardInviteDismissBtn: document.getElementById("clipboardInviteDismissBtn"),
    setOpenBridgesFolderBtn: document.getElementById("setOpenBridgesFolderBtn"),
    setOpenProModeBtn: document.getElementById("setOpenProModeBtn"),
    setRunNetDiagBtn: document.getElementById("setRunNetDiagBtn"),
    setNetDiagWrap: document.getElementById("setNetDiagWrap"),
    setNetDiagSummary: document.getElementById("setNetDiagSummary"),
    setNetDiagList: document.getElementById("setNetDiagList"),
    avPathsList: document.getElementById("avPathsList"),
    avAddExclusionsBtn: document.getElementById("avAddExclusionsBtn"),
    avOpenDefenderBtn: document.getElementById("avOpenDefenderBtn"),
    avCopyPathsBtn: document.getElementById("avCopyPathsBtn"),
    avStatusText: document.getElementById("avStatusText"),

    paletteFooterActions: document.getElementById("paletteFooterActions"),
    resetPaletteBtn: document.getElementById("resetPaletteBtn"),
    importPaletteBtn: document.getElementById("importPaletteBtn"),
    copyPaletteBtn: document.getElementById("copyPaletteBtn"),
    cancelSettingsBtn: document.getElementById("cancelSettingsBtn"),
    saveSettingsBtn: document.getElementById("saveSettingsBtn"),
  };

  // --- Color & Theme Engine ---

  function parseHexRgb(hex) {
    const clean = (hex || "").trim().replace(/^#/, "");
    if (!/^[0-9a-fA-F]{6}$/.test(clean)) return null;
    return [
      Number.parseInt(clean.slice(0, 2), 16),
      Number.parseInt(clean.slice(2, 4), 16),
      Number.parseInt(clean.slice(4, 6), 16),
    ];
  }

  function rgbToHex(r, g, b) {
    const clamp = (n) => Math.max(0, Math.min(255, Math.round(n)));
    return (
      "#" +
      [clamp(r), clamp(g), clamp(b)]
        .map((v) => v.toString(16).padStart(2, "0").toUpperCase())
        .join("")
    );
  }

  function mixHex(hexA, hexB, weightB) {
    const a = parseHexRgb(hexA) || [11, 14, 20];
    const b = parseHexRgb(hexB) || [230, 234, 240];
    const w = Math.max(0, Math.min(1, weightB));
    return rgbToHex(
      a[0] + (b[0] - a[0]) * w,
      a[1] + (b[1] - a[1]) * w,
      a[2] + (b[2] - a[2]) * w
    );
  }

  function hexToRgba(hex, alpha) {
    const rgb = parseHexRgb(hex) || [19, 24, 34];
    return `rgba(${rgb[0]}, ${rgb[1]}, ${rgb[2]}, ${alpha})`;
  }

  function relLuminance(hex) {
    const rgb = parseHexRgb(hex) || [0, 0, 0];
    const chan = rgb.map((v) => {
      const s = v / 255;
      return s <= 0.03928 ? s / 12.92 : Math.pow((s + 0.055) / 1.055, 2.4);
    });
    return 0.2126 * chan[0] + 0.7152 * chan[1] + 0.0722 * chan[2];
  }

  function contrastRatio(hexA, hexB) {
    const la = relLuminance(hexA);
    const lb = relLuminance(hexB);
    const lighter = Math.max(la, lb);
    const darker = Math.min(la, lb);
    return (lighter + 0.05) / (darker + 0.05);
  }

  function getActivePaletteForSettings(s) {
    if (s.themePreset && s.themePreset !== "custom" && PRESET_PALETTES[s.themePreset]) {
      return { ...PRESET_PALETTES[s.themePreset] };
    }
    return {
      bg: s.customPalette?.bg || "#0B0E14",
      surface: s.customPalette?.surface || "#131822",
      border: s.customPalette?.border || "#232D42",
      text: s.customPalette?.text || "#E6EAF0",
      accent: s.customPalette?.accent || "#3B82F6",
      ok: s.customPalette?.ok || "#22C55E",
    };
  }

  function applyPaletteToRoot(pal) {
    const root = document.documentElement.style;
    root.setProperty("--bg", pal.bg);
    root.setProperty("--surface", pal.surface);
    root.setProperty("--surface-alpha", hexToRgba(pal.surface, 0.9));
    root.setProperty("--surface-card", hexToRgba(pal.surface, 0.88));
    root.setProperty("--surface-2", mixHex(pal.surface, pal.text, 0.06));
    root.setProperty("--surface-hover", mixHex(pal.surface, pal.text, 0.11));
    root.setProperty("--input", mixHex(pal.bg, pal.surface, 0.35));
    root.setProperty("--border", pal.border);
    root.setProperty("--border-strong", mixHex(pal.border, pal.text, 0.14));
    root.setProperty("--text", pal.text);
    root.setProperty("--text-secondary", mixHex(pal.text, pal.bg, 0.32));
    root.setProperty("--muted", mixHex(pal.text, pal.bg, 0.56));
    root.setProperty("--accent", pal.accent);
    root.setProperty("--accent-hover", mixHex(pal.accent, "#000000", 0.18));
    root.setProperty("--accent-soft", hexToRgba(pal.accent, 0.14));
    root.setProperty("--accent-border", hexToRgba(pal.accent, 0.48));
    root.setProperty("--accent-ink", mixHex(pal.accent, "#FFFFFF", 0.38));
    root.setProperty("--ok", pal.ok);
    root.setProperty("--ok-hover", mixHex(pal.ok, "#000000", 0.22));
    root.setProperty("--ok-soft", hexToRgba(pal.ok, 0.12));
    root.setProperty("--ok-border", hexToRgba(pal.ok, 0.45));
    root.setProperty("--ok-ink", mixHex(pal.ok, "#FFFFFF", 0.42));
    root.setProperty("--net-line", mixHex(pal.border, pal.accent, 0.25));
  }

  function applyUiModeClass(mode) {
    const isPro = mode === "pro";
    document.body.classList.toggle("mode-pro", isPro);
    document.body.classList.toggle("mode-simple", !isPro);
    if (el.modeSimpleBtn) el.modeSimpleBtn.classList.toggle("active", !isPro);
    if (el.modeProBtn) el.modeProBtn.classList.toggle("active", isPro);
  }

  function applySettingsToUi() {
    applyUiModeClass(uiSettings.uiMode);
    applyPaletteToRoot(getActivePaletteForSettings(uiSettings));
    if (el.sbTrayStatus) {
      const trayTxt = uiSettings.minimizeToTray ? "вкл" : "выкл";
      el.sbTrayStatus.textContent = `Сворачивание в трей: ${trayTxt} · Авто-реконнект: вкл`;
    }
  }

  // --- Utilities & Banners ---

  function appendLog(line) {
    if (!el.logOutput) return;
    const ts = new Date().toLocaleTimeString("ru-RU", { hour12: false });
    const prev = el.logOutput.textContent;
    const next = prev ? `${prev}\n[${ts}] ${line}` : `[${ts}] ${line}`;
    const lines = next.split("\n");
    el.logOutput.textContent = lines.length > 200 ? lines.slice(-200).join("\n") : next;
    el.logOutput.scrollTop = el.logOutput.scrollHeight;
  }

  function showError(msg) {
    if (!msg) {
      el.errorBanner.classList.add("hidden");
      el.errorBanner.textContent = "";
      return;
    }
    el.errorBanner.textContent = msg;
    el.errorBanner.classList.remove("hidden");
  }

  function showInfo(msg) {
    if (!msg) {
      el.infoBanner.classList.add("hidden");
      el.infoBanner.textContent = "";
      return;
    }
    el.infoBanner.textContent = msg;
    el.infoBanner.classList.remove("hidden");
  }

  function showBusyOverlay(title, detail) {
    if (!el.busyOverlay) return;
    if (el.busyOverlayTitle) {
      el.busyOverlayTitle.textContent = title || "Выполнение…";
    }
    if (el.busyOverlayDetail) {
      el.busyOverlayDetail.textContent = detail || "Пожалуйста, подождите…";
    }
    isBusyOverlayVisible = true;
    el.busyOverlay.classList.remove("hidden");
    if (document.activeElement instanceof HTMLElement) {
      document.activeElement.blur();
    }
  }

  function updateBusyOverlay(detail, title) {
    if (!el.busyOverlay) return;
    if (title !== undefined && el.busyOverlayTitle) {
      el.busyOverlayTitle.textContent = title;
    }
    if (detail !== undefined && el.busyOverlayDetail) {
      el.busyOverlayDetail.textContent = detail;
    }
  }

  function hideBusyOverlay() {
    isBusyOverlayVisible = false;
    if (!el.busyOverlay) return;
    el.busyOverlay.classList.add("hidden");
  }

  function isEditableContextTarget(target) {
    if (!(target instanceof HTMLElement)) return false;
    if (target.disabled || target.readOnly) return false;
    const tag = target.tagName;
    if (tag === "TEXTAREA") return true;
    if (tag !== "INPUT") return false;
    const t = (target.type || "text").toLowerCase();
    return ["text", "search", "url", "email", "password", "number"].includes(t);
  }

  let activeCtxMenu = null;

  function closeCustomCtxMenu() {
    if (activeCtxMenu && activeCtxMenu.parentNode) {
      activeCtxMenu.parentNode.removeChild(activeCtxMenu);
    }
    activeCtxMenu = null;
  }

  function showCustomCtxMenu(x, y, headerText, items) {
    closeCustomCtxMenu();
    const menu = document.createElement("div");
    menu.className = "ctx-menu";
    menu.setAttribute("role", "menu");
    if (headerText) {
      const hdr = document.createElement("div");
      hdr.className = "ctx-header";
      hdr.textContent = headerText;
      menu.appendChild(hdr);
    }
    for (const item of items) {
      if (item.sep) {
        const sep = document.createElement("div");
        sep.className = "ctx-sep";
        menu.appendChild(sep);
        continue;
      }
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "ctx-item" + (item.primary ? " is-primary" : "");
      btn.textContent = item.label;
      btn.disabled = Boolean(item.disabled);
      btn.addEventListener("click", async () => {
        closeCustomCtxMenu();
        if (typeof item.onClick === "function") {
          await item.onClick();
        }
      });
      menu.appendChild(btn);
    }
    document.body.appendChild(menu);
    const rect = menu.getBoundingClientRect();
    const nx = Math.max(8, Math.min(x, window.innerWidth - rect.width - 8));
    const ny = Math.max(8, Math.min(y, window.innerHeight - rect.height - 8));
    menu.style.left = `${nx}px`;
    menu.style.top = `${ny}px`;
    activeCtxMenu = menu;
  }

  function openEditableContextMenu(target, x, y) {
    const readOnly = Boolean(target.readOnly || target.disabled);
    const hasSel = (target.selectionEnd || 0) > (target.selectionStart || 0);
    showCustomCtxMenu(x, y, null, [
      {
        label: "Вырезать",
        disabled: readOnly || !hasSel,
        onClick: async () => {
          const start = target.selectionStart || 0;
          const end = target.selectionEnd || 0;
          const sel = target.value.slice(start, end);
          if (!sel) return;
          try { await invoke("write_clipboard_text", { text: sel }); } catch {}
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
          try { await invoke("write_clipboard_text", { text: sel }); } catch {}
          target.focus();
        },
      },
      {
        label: "Вставить",
        disabled: readOnly,
        onClick: async () => {
          try {
            const txt = await invoke("read_clipboard_text");
            if (typeof txt === "string" && txt.length > 0) {
              const start = target.selectionStart ?? target.value.length;
              const end = target.selectionEnd ?? target.value.length;
              target.setRangeText(txt, start, end, "end");
              target.dispatchEvent(new Event("input", { bubbles: true }));
            }
          } catch {}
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
    const sess = daemonState?.session;
    const myName = daemonState?.playerName || "";
    const isSelf = peer.playerName === myName;
    const role = peer.isHost ? "Хост" : "Друг";
    const ping = typeof peer.pingMs === "number" ? ` · ${peer.pingMs} мс` : "";
    const gameName = sess?.gameName || "игра";
    const inviteCode = currentInviteCode || uiSettings?.lastSession?.inviteCode || "";
    const items = [];
    if (!isSelf) {
      items.push({
        label: "Пригласить в лобби",
        primary: true,
        onClick: async () => {
          const lobbyTag = sess?.gameLobbyId ? ` [lobby:${sess.gameLobbyId}]` : "";
          const text = `@${peer.playerName} Приглашаю в лобби «${gameName}»${lobbyTag}`;
          try {
            daemonState = await invoke("send_chat_message", { text, kind: "invite" });
            render();
            showInfo(`Приглашение отправлено игроку ${peer.playerName}`);
          } catch (err) {
            showError(String(err));
          }
        },
      });
    }
    if (peer.isHost && sess?.status === "joined" && sess?.gameLobbyId && sess?.gameId) {
      items.push({
        label: "Присоединиться к лобби",
        primary: true,
        onClick: async () => {
          try {
            await invoke("join_running_game_lobby", { gameId: sess.gameId, lobbyId: sess.gameLobbyId });
            showInfo("Команда входа в лобби отправлена игре");
          } catch (err) {
            showError(String(err));
          }
        },
      });
    }
    items.push({
      label: "Написать в чат",
      onClick: () => {
        if (el.sgChatInput) {
          el.sgChatInput.value = `@${peer.playerName} `;
          el.sgChatInput.focus();
        }
      },
    });
    items.push({
      label: "Отправить конфиг",
      onClick: async () => {
        const mods = getSelectedGame()?.inspection?.modManifest?.mods?.length || 0;
        const tr = uiSettings?.hostTransport || "iroh";
        const text = `@${peer.playerName} Конфиг: ${gameName} · транспорт ${tr} · модов ${mods}`;
        try {
          daemonState = await invoke("send_chat_message", { text, kind: "config" });
          render();
          showInfo("Конфиг отправлен в чат комнаты");
        } catch (err) {
          showError(String(err));
        }
      },
    });
    if (inviteCode) {
      items.push({ sep: true });
      items.push({
        label: "Копировать ссылку приглашения",
        onClick: async () => {
          try {
            await invoke("write_clipboard_text", { text: `https://darirok2.github.io/LocalMulti/join/#${inviteCode}` });
            showInfo("Ссылка приглашения скопирована");
          } catch {}
        },
      });
      items.push({
        label: "Копировать код LM-…",
        onClick: async () => {
          try {
            await invoke("write_clipboard_text", { text: inviteCode });
            showInfo("Код приглашения скопирован");
          } catch {}
        },
      });
    }
    showCustomCtxMenu(x, y, `${peer.playerName} · ${role}${ping}`, items);
  }

  function pickMissingSharedBridge(session) {
    if (!session || session.status !== "joined") return null;
    if (session.sharedSteamBridge && !bridgesStatus?.steamBridgePresent) {
      return {
        cmd: "accept_shared_steam_bridge",
        label: "Steam LAN-мост",
        offer: session.sharedSteamBridge,
      };
    }
    if (session.sharedEosBridge && !bridgesStatus?.eosBridgePresent) {
      return {
        cmd: "accept_shared_eos_bridge",
        label: "EOS LAN-мост",
        offer: session.sharedEosBridge,
      };
    }
    if (session.sharedBepinexLoader && !bridgesStatus?.bepinexLoaderPresent) {
      return {
        cmd: "accept_shared_bepinex_loader",
        label: "загрузчик BepInEx",
        offer: session.sharedBepinexLoader,
      };
    }
    return null;
  }

  function makePingPill(pingMs) {
    const pill = document.createElement("span");
    if (typeof pingMs !== "number" || !Number.isFinite(pingMs)) {
      pill.className = "ping-pill";
      pill.textContent = "— мс";
      return pill;
    }
    const tier = pingMs < 60 ? "ping-ok" : pingMs < 140 ? "ping-warn" : "ping-err";
    pill.className = `ping-pill ${tier}`;
    pill.textContent = `${Math.max(0, Math.round(pingMs))} мс`;
    return pill;
  }

  let lastCrashReport = null;
  let crashGuardSaveStatus = null;

  function showCrashGuard(report) {
    if (!report || !el.crashGuardBanner) return;
    lastCrashReport = report;
    crashGuardSaveStatus = null;
    el.crashGuardTitle.textContent = `Crash Guard: «${report.gameName || "Игра"}» завершилась через ${report.elapsedSecs ?? 0} с`;
    el.crashGuardSummary.textContent = report.summary || "";
    const logText = (report.logTail || "").trim();
    if (el.crashGuardDetails && el.crashGuardLogPre) {
      el.crashGuardLogPre.textContent = logText;
      el.crashGuardDetails.classList.toggle("hidden", !logText);
    }
    if (el.crashRestoreSaveBtn) {
      const hasSnap = Boolean(
        report.gameId &&
          report.gameId === selectedGameId &&
          currentSaveStatus &&
          (currentSaveStatus.snapshots || []).length > 0
      );
      if (hasSnap) {
        crashGuardSaveStatus = currentSaveStatus;
      }
      el.crashRestoreSaveBtn.classList.toggle("hidden", !hasSnap);
    }
    el.crashGuardBanner.classList.remove("hidden");

    if (report.gameId) {
      const targetId = report.gameId;
      invoke("get_save_status", { gameId: targetId })
        .then((status) => {
          if (lastCrashReport?.gameId !== targetId) return;
          crashGuardSaveStatus = status || null;
          if (el.crashRestoreSaveBtn) {
            const hasSnap = Boolean(status && (status.snapshots || []).length > 0);
            el.crashRestoreSaveBtn.classList.toggle("hidden", !hasSnap);
          }
        })
        .catch(() => {});
    }
  }

  function hideCrashGuard() {
    lastCrashReport = null;
    crashGuardSaveStatus = null;
    if (el.crashGuardBanner) {
      el.crashGuardBanner.classList.add("hidden");
    }
  }

  function renderNetDiagReport(report, wrapEl, summaryEl, listEl) {
    if (!report || !wrapEl || !summaryEl || !listEl) return;
    summaryEl.textContent = report.summary || "";
    while (listEl.firstChild) {
      listEl.removeChild(listEl.firstChild);
    }
    for (const chk of report.checks || []) {
      const row = document.createElement("div");
      row.className = "diag-check-row";
      const dot = document.createElement("span");
      const statusCls = chk.status === "ok" ? "diag-dot-ok" : chk.status === "err" ? "diag-dot-err" : "diag-dot-warn";
      dot.className = `diag-dot ${statusCls}`;
      const body = document.createElement("div");
      const title = document.createElement("div");
      title.className = "diag-check-title";
      title.textContent = chk.title || chk.id;
      const detail = document.createElement("div");
      detail.className = "diag-check-detail";
      detail.textContent = chk.detail || "";
      body.appendChild(title);
      body.appendChild(detail);
      row.appendChild(dot);
      row.appendChild(body);
      listEl.appendChild(row);
    }
    wrapEl.classList.remove("hidden");
  }

  async function runNetworkSelfTest(triggerBtn) {
    const origText = triggerBtn ? triggerBtn.textContent : "";
    if (triggerBtn) {
      triggerBtn.disabled = true;
      triggerBtn.textContent = "Проверка…";
    }
    showError("");
    try {
      const report = await invoke("run_network_diagnostics");
      renderNetDiagReport(report, el.diagNetWrap, el.diagNetSummary, el.diagNetList);
      renderNetDiagReport(report, el.setNetDiagWrap, el.setNetDiagSummary, el.setNetDiagList);
      if (el.diagNetWrap && activeTab === "diag") {
        el.diagNetWrap.scrollIntoView({ behavior: "smooth", block: "nearest" });
      }
      showInfo(`Диагностика сети: ${report.summary}`);
      appendLog(`Диагностика сети: ${report.summary}`);
    } catch (err) {
      showError(String(err));
    } finally {
      if (triggerBtn) {
        triggerBtn.disabled = false;
        triggerBtn.textContent = origText;
      }
    }
  }

  function setDaemonStatus(ok, text) {
    el.daemonStatusPill.classList.remove("status-connecting", "status-ok", "status-err");
    el.daemonStatusPill.classList.add(ok ? "status-ok" : "status-err");
    el.daemonStatusText.textContent = text;
  }

  let tunnelStatus = null;
  let detectedClipboardInvite = "";
  let dismissedClipboardInvite = "";

  function formatTunnelKind(st) {
    if (!st || !st.activeMode) return "Готов";
    const kind = st.connectionKind === "direct_p2p" ? "P2P" : st.connectionKind === "relay" ? "Relay" : "Туннель";
    const rtt = Number.isFinite(st.rttMs) ? ` · ${st.rttMs} мс` : "";
    return `${kind}${rtt}`;
  }

  function renderPortholeTunnelBar() {
    if (!el.portholeTunnelBar) return;
    if (tunnelStatus?.activeMode && tunnelStatus.provider === "iroh") {
      el.portholeTunnelBar.classList.remove("hidden");
      const kindLabel = formatTunnelKind(tunnelStatus);
      const role = tunnelStatus.activeMode === "expose" ? "хост" : "подключение";
      el.ptBarStatusText.textContent = `P2P-туннель iroh (${role} · ${kindLabel})`;
      if (tunnelStatus.activeMode === "expose" && tunnelStatus.shareToken) {
        el.ptBarCodeChip.textContent = tunnelStatus.shareToken.slice(0, 22) + "…";
        el.ptBarCodeChip.classList.remove("hidden");
        el.ptBarCopyBtn.classList.remove("hidden");
      } else {
        const ep = tunnelStatus.endpoints?.session || "";
        el.ptBarCodeChip.textContent = ep;
        el.ptBarCodeChip.classList.toggle("hidden", !ep);
        el.ptBarCopyBtn.classList.add("hidden");
      }
      return;
    }
    const mode = portholeStatus?.activeMode;
    if (!mode) {
      el.portholeTunnelBar.classList.add("hidden");
      return;
    }
    el.portholeTunnelBar.classList.remove("hidden");
    const sessionStatus = state?.session?.status || "idle";
    if (mode === "expose") {
      const code = portholeStatus.shareCode || "";
      const reuseHint = sessionStatus === "idle" ? " · переиспользуется при смене игры" : "";
      el.ptBarStatusText.textContent = "Туннель Porthole активен (хост)" + reuseHint;
      if (code) {
        el.ptBarCodeChip.textContent = code;
        el.ptBarCodeChip.classList.remove("hidden");
        el.ptBarCopyBtn.classList.remove("hidden");
      } else {
        el.ptBarCodeChip.classList.add("hidden");
        el.ptBarCopyBtn.classList.add("hidden");
      }
    } else {
      const ep = portholeStatus.localEndpoint || "";
      el.ptBarStatusText.textContent = "Туннель Porthole активен (подключение)";
      if (ep) {
        el.ptBarCodeChip.textContent = ep;
        el.ptBarCodeChip.classList.remove("hidden");
      } else {
        el.ptBarCodeChip.classList.add("hidden");
      }
      el.ptBarCopyBtn.classList.add("hidden");
    }
  }

  function renderPortholePill() {
    el.portholePill.classList.remove("status-ok", "status-warn");
    if (!portholeStatus || !portholeStatus.available) {
      el.portholeStatusText.textContent = "Porthole: не найден";
      renderPortholeTunnelBar();
      return;
    }
    if (portholeStatus.activeMode) {
      el.portholePill.classList.add("status-ok");
      el.portholeStatusText.textContent =
        portholeStatus.activeMode === "expose" ? "Porthole: хост" : "Porthole: туннель";
    } else {
      el.portholePill.classList.add("status-warn");
      el.portholeStatusText.textContent = "Porthole: готов";
    }
    renderPortholeTunnelBar();
  }

  function formatBytes(bytes) {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
  }

  function formatModDiffSummary(diff) {
    if (!diff) return { text: "Неизвестно", badgeClass: "badge-muted" };
    if (diff.isCompatible) return { text: "Совпадают", badgeClass: "badge-ok" };
    const parts = [];
    if (diff.missingOnClient.length > 0) parts.push(`-${diff.missingOnClient.length}`);
    if (diff.extraOnClient.length > 0) parts.push(`+${diff.extraOnClient.length}`);
    if (diff.versionMismatch.length > 0) parts.push(`≠${diff.versionMismatch.length}`);
    return { text: `Отличия (${parts.join(" ")})`, badgeClass: "badge-warn" };
  }

  function formatModDiffDetail(diff) {
    const lines = [];
    if (diff.missingOnClient.length > 0) lines.push(`Не хватает: ${diff.missingOnClient.join(", ")}`);
    if (diff.extraOnClient.length > 0) lines.push(`Лишние: ${diff.extraOnClient.join(", ")}`);
    if (diff.versionMismatch.length > 0) {
      lines.push(`Другие версии: ${diff.versionMismatch.join(", ")}`);
    }
    return lines.join(" | ");
  }

  function chooseGameCompatibility(insp) {
    const stack = insp?.networkingStack || [];
    const hasSteam = stack.some((s) => s.toLowerCase().startsWith("steamworks"));
    const hasEos = stack.some((s) => s.toLowerCase() === "epic online services");
    const hasPhoton = stack.some((s) => s.toLowerCase() === "photon");
    const hasUnityAuth = stack.some((s) => s.toLowerCase() === "unity.services.authentication");

    if (insp.hasAntiCheat) {
      return {
        mode: insp.steamAppId ? "steam" : "direct",
        shortLabel: "Античит",
        fullLabel: "Античит (без LAN-моста)",
        badgeClass: "badge-err",
      };
    }
    if (hasPhoton) {
      return {
        mode: "bridge",
        shortLabel: hasSteam ? "Photon + LAN" : "Локальный Photon",
        fullLabel: hasSteam
          ? "Локальный Photon (встроен) + Steam LAN"
          : "Локальный Photon-сервер (встроен)",
        badgeClass: "badge-accent",
      };
    }
    if (hasEos && (bridgesStatus?.eosBridgePresent || !hasSteam)) {
      return {
        mode: "bridge",
        shortLabel: "EOS-мост",
        fullLabel: "EOS LAN-мост",
        badgeClass: "badge-accent",
      };
    }
    if (hasUnityAuth) {
      return {
        mode: "bridge",
        shortLabel: "LAN + Unity",
        fullLabel: "LAN-мост + Unity Offline",
        badgeClass: "badge-accent",
      };
    }
    if (hasSteam && bridgesStatus?.steamBridgePresent) {
      return {
        mode: "bridge",
        shortLabel: "LAN-мост",
        fullLabel: "LAN-мост (Zero-Overwrite)",
        badgeClass: "badge-ok",
      };
    }
    if (insp.steamAppId) {
      return {
        mode: "steam",
        shortLabel: "Steam кооп",
        fullLabel: "Steam кооп",
        badgeClass: "badge-ok",
      };
    }
    return {
      mode: "direct",
      shortLabel: "Локально",
      fullLabel: "Прямой запуск",
      badgeClass: "badge-muted",
    };
  }

  async function loadArtworkInto(imgEl, filePath) {
    if (!imgEl) return false;
    if (!filePath) {
      imgEl.classList.add("hidden");
      imgEl.removeAttribute("src");
      return false;
    }
    if (artworkCache.has(filePath)) {
      const cached = artworkCache.get(filePath);
      if (cached) {
        imgEl.src = cached;
        imgEl.classList.remove("hidden");
        return true;
      }
      imgEl.classList.add("hidden");
      return false;
    }
    try {
      const dataUrl = await invoke("read_artwork_data_url", { path: filePath });
      artworkCache.set(filePath, dataUrl);
      imgEl.src = dataUrl;
      imgEl.classList.remove("hidden");
      return true;
    } catch {
      artworkCache.set(filePath, null);
      imgEl.classList.add("hidden");
      return false;
    }
  }

  function populateAdapters(currentBindIp) {
    while (el.adapterSelect.firstChild) {
      el.adapterSelect.removeChild(el.adapterSelect.firstChild);
    }

    const allOpt = document.createElement("option");
    allOpt.value = "0.0.0.0";
    allOpt.textContent = "Все LAN/VPN (0.0.0.0)";
    el.adapterSelect.appendChild(allOpt);

    for (const adapter of adapters) {
      const opt = document.createElement("option");
      opt.value = adapter.ip;
      const tag = adapter.isRecommended ? " [LAN]" : "";
      opt.textContent = `${adapter.name} (${adapter.ip})${tag}`;
      el.adapterSelect.appendChild(opt);
    }

    if (currentBindIp && Array.from(el.adapterSelect.options).some((o) => o.value === currentBindIp)) {
      el.adapterSelect.value = currentBindIp;
    } else {
      el.adapterSelect.value = "0.0.0.0";
    }
  }

  function getSelectedGame() {
    if (!state || !state.games || state.games.length === 0) return null;
    return state.games.find((g) => g.id === selectedGameId) || null;
  }

  function getModProfileForGame(gameId) {
    return uiSettings.modProfiles?.[gameId] === "vanilla" ? "vanilla" : "coop";
  }

  function setView(viewName) {
    currentView = viewName;
    const isGame = viewName === "game" && Boolean(getSelectedGame());
    el.libraryView.classList.toggle("hidden", isGame);
    el.gameView.classList.toggle("hidden", !isGame);
    el.backToLibBtn.classList.toggle("hidden", !isGame);
    if (el.quickInviteBar) {
      el.quickInviteBar.classList.toggle("hidden", isGame);
    }
    if (el.sgMoreMenu) {
      el.sgMoreMenu.classList.add("hidden");
    }
    if (!isGame) {
      currentView = "library";
    }
  }

  function setTab(tabName) {
    activeTab = tabName;
    el.tabBtnLobby.classList.toggle("active", tabName === "lobby");
    el.tabBtnMods.classList.toggle("active", tabName === "mods");
    el.tabBtnDiag.classList.toggle("active", tabName === "diag");
    el.tabLobby.classList.toggle("hidden", tabName !== "lobby");
    el.tabMods.classList.toggle("hidden", tabName !== "mods");
    el.tabDiag.classList.toggle("hidden", tabName !== "diag");
  }

  async function refreshModLibraryPath(gameId) {
    try {
      modLibraryDir = await invoke("get_mod_library_dir", { gameId });
      el.modLibPathText.textContent = modLibraryDir;
    } catch {
      modLibraryDir = "";
      el.modLibPathText.textContent = "";
    }
  }

  async function refreshSaveStatus(gameId) {
    if (!gameId) return;
    try {
      currentSaveStatus = await invoke("get_save_status", { gameId });
    } catch {
      currentSaveStatus = null;
    }
    renderSimpleSaveBlock();
  }

  function isGameCurrentlyRunning(gameId) {
    return Boolean(gameId && runningGameStatus.gameId === gameId && runningGameStatus.running);
  }

  async function refreshRunningGameStatus(gameId) {
    if (!gameId || isCheckingRunningGame) return runningGameStatus;
    isCheckingRunningGame = true;
    try {
      const next = await invoke("get_running_game_status", { gameId });
      const changed =
        runningGameStatus.gameId !== next.gameId ||
        runningGameStatus.running !== Boolean(next.running) ||
        runningGameStatus.pid !== (next.pid ?? null);
      runningGameStatus = {
        gameId: next.gameId,
        running: Boolean(next.running),
        pid: next.pid ?? null,
      };
      if (changed && selectedGameId === gameId) {
        renderAll();
      }
      return runningGameStatus;
    } catch {
      return runningGameStatus;
    } finally {
      isCheckingRunningGame = false;
    }
  }

  async function openGamePage(gameId) {
    selectedGameId = gameId;
    currentSaveStatus = null;
    setView("game");
    setTab("lobby");
    renderAll();
    refreshModLibraryPath(gameId);
    refreshSaveStatus(gameId);
    refreshSaveSlots(gameId);
    refreshRunningGameStatus(gameId);
  }

  // --- Connection method (Porthole / Radmin / LAN) ---

  function wantsIrohTransport() {
    return String(uiSettings.hostTransport || "iroh") === "iroh";
  }

  function wantsPortholeTransport() {
    return String(uiSettings.hostTransport || "iroh") === "porthole";
  }

  function isNoiseAdapter(adapter) {
    const name = String(adapter?.name || "").toLowerCase();
    const ip = String(adapter?.ip || "");
    // Keep co-op VPN adapters out of the noise filter so direct invites can
    // prefer Radmin / ZeroTier / SoftEther / Tailscale even on wintun/tap.
    const isCoopVpn =
      name.includes("radmin") ||
      name.includes("zerotier") ||
      name.includes("hamachi") ||
      name.includes("tailscale") ||
      name.includes("logmein") ||
      name.includes("softether") ||
      name.includes("nebula") ||
      name.includes("netbird");
    if (isCoopVpn) return false;
    if (/^169\.254\./.test(ip)) return true;
    return (
      name.includes("happ") ||
      name.includes("sing-tun") ||
      name.includes("outline") ||
      name.includes("wireguard") ||
      name.includes("openvpn") ||
      name.includes("wintun") ||
      name.includes("tap-windows") ||
      name.includes("vethernet") ||
      name.includes("wsl") ||
      name.includes("hyper-v") ||
      name.includes("bluetooth")
    );
  }

  function isVirtualLanAdapter(adapter) {
    const name = String(adapter?.name || "").toLowerCase();
    return (
      name.includes("radmin") ||
      name.includes("zerotier") ||
      name.includes("hamachi") ||
      name.includes("tailscale") ||
      name.includes("logmein") ||
      name.includes("softether") ||
      name.includes("nebula") ||
      name.includes("netbird")
    );
  }

  function isPrivateLanIp(ip) {
    return /^(192\.168\.|10\.|172\.(1[6-9]|2\d|3[01])\.)/.test(String(ip || ""));
  }

  function friendlyAdapterTitle(adapter) {
    const name = String(adapter?.name || "Адаптер");
    const lower = name.toLowerCase();
    if (lower.includes("radmin")) return "Radmin VPN";
    if (lower.includes("zerotier")) return "ZeroTier";
    if (lower.includes("hamachi")) return "Hamachi";
    if (lower.includes("tailscale")) return "Tailscale";
    if (
      lower.includes("wi-fi") ||
      lower.includes("wifi") ||
      lower.includes("wireless") ||
      name.includes("Беспровод")
    ) {
      return "Wi‑Fi";
    }
    if (lower.includes("ethernet")) return "Ethernet";
    return name;
  }

  function portholeBadgeInfo() {
    if (!portholeStatus || !portholeStatus.available) {
      return { text: "Не найден", cls: "transport-badge-err" };
    }
    if (portholeStatus.activeMode === "expose") {
      return { text: "Туннель активен", cls: "transport-badge-ok" };
    }
    if (portholeStatus.activeMode === "connect") {
      return { text: "Подключён", cls: "transport-badge-ok" };
    }
    return { text: "Готов", cls: "transport-badge-ok" };
  }

  function pickDirectInviteAdapter() {
    const usable = (adapters || []).filter((a) => a?.ip && !isNoiseAdapter(a));
    const virtual = usable.find((a) => isVirtualLanAdapter(a));
    if (virtual) return virtual;
    const lan = usable.find((a) => isPrivateLanIp(a.ip) && a.isRecommended);
    if (lan) return lan;
    const lanAny = usable.find((a) => isPrivateLanIp(a.ip));
    if (lanAny) return lanAny;
    return usable.find((a) => a.isRecommended) || usable[0] || null;
  }

  function describeDirectInviteTarget() {
    const a = pickDirectInviteAdapter();
    if (!a) return "Адрес для приглашения появится после обнаружения сети";
    return "В приглашение попадёт " + friendlyAdapterTitle(a) + " · " + a.ip;
  }

  function buildTransportOptions() {
    const ph = portholeBadgeInfo();
    const directAdapter = pickDirectInviteAdapter();
    const irohBadge =
      tunnelStatus?.provider === "iroh" && tunnelStatus.activeMode
        ? formatTunnelKind(tunnelStatus)
        : "Готов";
    return [
      {
        id: "iroh",
        kind: "iroh",
        title: "Встроенный P2P (iroh)",
        subtitle: "Из коробки · QUIC P2P + релей, без сторонних программ",
        badgeText: irohBadge,
        badgeClass: "transport-badge-ok",
        disabled: false,
      },
      {
        id: "porthole",
        kind: "porthole",
        title: "Porthole (standalone)",
        subtitle: "Внешний CLI SeStudio/porthole · STUN/TURN",
        badgeText: ph.text,
        badgeClass: ph.cls,
        disabled: false,
      },
      {
        id: "direct",
        kind: "direct",
        title: "Прямое подключение",
        subtitle: describeDirectInviteTarget(),
        badgeText: directAdapter ? "Готово" : "Нет сети",
        badgeClass: directAdapter ? "transport-badge-ok" : "transport-badge-warn",
        disabled: false,
      },
    ];
  }

  function selectedTransportId() {
    if (wantsIrohTransport()) return "iroh";
    return wantsPortholeTransport() ? "porthole" : "direct";
  }

  function transportHintText(opt) {
    if (!opt) return "";
    if (opt.kind === "iroh") {
      return "Встроенный зашифрованный QUIC-туннель с авто-переключением порта игры и реконнектом.";
    }
    if (opt.kind === "porthole") {
      if (!portholeStatus?.available) {
        return "Porthole CLI не найден. Скачайте standalone-версию в Настройках или выберите P2P (iroh).";
      }
      return "При создании комнаты туннель откроется сам; в код LM-… попадёт portholeCode.";
    }
    return "Локальная сеть, Radmin, ZeroTier и похожие клиенты. Туннель не нужен.";
  }

  function renderTransportListInto(container, hintEl) {
    if (!container) return;
    while (container.firstChild) container.removeChild(container.firstChild);
    const options = buildTransportOptions();
    const selectedId = selectedTransportId();
    const selectedOpt = options.find((o) => o.id === selectedId) || options[0];

    for (const opt of options) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "transport-card" + (opt.id === selectedOpt.id ? " selected" : "");
      btn.setAttribute("role", "option");
      btn.setAttribute("aria-selected", opt.id === selectedOpt.id ? "true" : "false");
      if (opt.disabled) {
        btn.disabled = true;
        btn.classList.add("is-disabled");
      }

      const top = document.createElement("div");
      top.className = "transport-card-top";
      const title = document.createElement("span");
      title.className = "transport-card-title";
      title.textContent = opt.title;
      const badge = document.createElement("span");
      badge.className = "transport-badge " + (opt.badgeClass || "");
      badge.textContent = opt.badgeText || "";
      top.appendChild(title);
      top.appendChild(badge);

      const sub = document.createElement("span");
      sub.className = "transport-card-sub";
      sub.textContent = opt.subtitle;

      btn.appendChild(top);
      btn.appendChild(sub);
      btn.addEventListener("click", () => {
        if (opt.disabled) return;
        setHostTransport(opt.kind);
      });
      container.appendChild(btn);
    }

    if (hintEl) {
      hintEl.textContent = transportHintText(selectedOpt);
    }
  }

  function renderTransportSelectors() {
    renderTransportListInto(el.sgTransportList, el.sgTransportHint);
    renderTransportListInto(el.proTransportList, el.proTransportHint);
  }

  async function setHostTransport(kind) {
    const nextKind = kind === "direct" ? "direct" : kind === "porthole" ? "porthole" : "iroh";
    const prevKind = String(uiSettings.hostTransport || "iroh");
    const nextIp = "";
    const prevIp = String(uiSettings.hostAdapterIp || "");
    if (prevKind === nextKind && prevIp === nextIp) {
      renderTransportSelectors();
      return;
    }
    uiSettings.hostTransport = nextKind;
    uiSettings.hostAdapterIp = nextIp;
    try {
      uiSettings = await invoke("save_ui_settings", { newSettings: uiSettings });
    } catch (err) {
      showError(String(err));
    }
    if (el.adapterSelect && el.adapterSelect.value !== "0.0.0.0") {
      el.adapterSelect.value = "0.0.0.0";
      try {
        await applyProfile();
      } catch {}
    }
    renderTransportSelectors();
    const game = getSelectedGame();
    if (
      game &&
      state?.session &&
      (!state.session.gameId || state.session.gameId === game.id) &&
      (state.session.status === "hosting" || state.session.status === "joined")
    ) {
      if (state.session.status === "hosting") {
        const sessionPort = state.session.sessionPort || clampPort(el.sessionPortInput?.value, 47821);
        const gamePort = clampPort(el.gamePortInput?.value, 47584);
        if (nextKind === "direct") {
          try {
            tunnelStatus = await invoke("tunnel_stop");
            portholeStatus = await invoke("get_porthole_status");
          } catch {}
        } else if (
          nextKind === "iroh" &&
          !(tunnelStatus?.provider === "iroh" && tunnelStatus.activeMode === "expose")
        ) {
          try {
            await ensurePortholeExposedForHost(sessionPort, gamePort);
          } catch (err) {
            showError("Не удалось открыть P2P-туннель iroh: " + err);
          }
        } else if (nextKind === "porthole" && portholeStatus?.activeMode !== "expose") {
          try {
            await ensurePortholeExposedForHost(sessionPort, gamePort);
          } catch (err) {
            showError("Не удалось открыть туннель Porthole: " + err);
          }
        }
      }
      lastInvitePayloadKey = "";
      await refreshCurrentInviteCode(game);
      renderAll();
    }
  }

  async function copyInviteNow(successMsg, asDeepLink = false) {
    const game = getSelectedGame();
    showError("");
    try {
      portholeStatus = await invoke("get_porthole_status");
    } catch {}
    try {
      tunnelStatus = await invoke("get_tunnel_status");
    } catch {}

    const hosting = state?.session?.status === "hosting";
    if (hosting && wantsIrohTransport()) {
      const irohReady =
        tunnelStatus?.provider === "iroh" &&
        tunnelStatus.activeMode === "expose" &&
        Boolean(tunnelStatus.shareToken);
      if (!irohReady) {
        try {
          const sessionPort = state.session.sessionPort || clampPort(el.sessionPortInput?.value, 47821);
          const gamePort = clampPort(el.gamePortInput?.value, 47584);
          await ensurePortholeExposedForHost(sessionPort, gamePort);
        } catch (err) {
          showError("P2P-туннель iroh не готов: " + err);
          return;
        }
      }
    }

    lastInvitePayloadKey = "";
    await refreshCurrentInviteCode(game);

    if (hosting && wantsPortholeTransport()) {
      if (!portholeStatus?.available) {
        showError("Porthole не найден — выберите прямое подключение или установите Porthole");
        return;
      }
      if (portholeStatus.activeMode !== "expose" || !portholeStatus.shareCode) {
        showError("Туннель Porthole ещё не готов — подождите пару секунд и нажмите копировать снова");
        return;
      }
    }
    if (!currentInviteCode) {
      showError("Код приглашения ещё не готов");
      return;
    }
    const textToCopy = asDeepLink
      ? `${WEB_JOIN_BASE_URL}${currentInviteCode}`
      : currentInviteCode;
    const ok = await copyTextToClipboard(textToCopy);
    if (ok) {
      showInfo(
        successMsg ||
          (asDeepLink
            ? "Кликабельная ссылка скопирована — отправьте её в Discord или Telegram"
            : "Код приглашения LM-… скопирован — отправьте его другу")
      );
    } else {
      showError(
        asDeepLink
          ? "Не удалось скопировать ссылку в буфер обмена"
          : "Не удалось скопировать код в буфер обмена"
      );
    }
  }

  async function copyTextToClipboard(text) {
    try {
      await invoke("write_clipboard_text", { text: String(text || "") });
      return true;
    } catch {
      return false;
    }
  }

  async function ensurePortholeExposedForHost(sessionPort, gamePort) {
    if (wantsIrohTransport()) {
      showInfo("Открываю встроенный P2P-туннель iroh…");
      tunnelStatus = await invoke("tunnel_expose", {
        provider: "iroh",
        port: sessionPort,
        gamePort,
      });
      if (!tunnelStatus?.shareToken || tunnelStatus.activeMode !== "expose") {
        throw new Error("Не удалось получить тикет P2P-туннеля iroh");
      }
      renderPortholeTunnelBar();
      return tunnelStatus;
    }
    try {
      portholeStatus = await invoke("get_porthole_status");
    } catch {}
    if (!portholeStatus?.available) {
      throw new Error("Porthole CLI не найден");
    }
    const alreadyExposed = portholeStatus.activeMode === "expose" && Boolean(portholeStatus.shareCode);
    if (alreadyExposed) {
      updateBusyOverlay("Переиспользую активный туннель Porthole…");
    } else {
      showInfo("Открываю туннель Porthole…");
    }
    portholeStatus = await invoke("porthole_expose", {
      port: sessionPort,
      gamePort,
    });
    if (!portholeStatus?.shareCode || portholeStatus.activeMode !== "expose") {
      throw new Error("Porthole не вернул код туннеля");
    }
    return portholeStatus;
  }


  // --- Invite Code & Auto-Reconnect ---

  function isTunnelAdapter(adapter) {
    return isNoiseAdapter(adapter);
  }

  function pickInviteAdapter() {
    return pickDirectInviteAdapter();
  }

  function resolveDirectAddrForInvite(session) {
    if (!session?.sessionPort) return session?.hostAddr || null;
    if (!wantsPortholeTransport()) {
      const rec = pickDirectInviteAdapter();
      if (rec?.ip) {
        return `${rec.ip}:${session.sessionPort}`;
      }
    }
    if (session.hostAddr && !session.hostAddr.startsWith("0.0.0.0")) {
      return session.hostAddr;
    }
    const rec = pickDirectInviteAdapter();
    if (rec?.ip) {
      return `${rec.ip}:${session.sessionPort}`;
    }
    return session.hostAddr || null;
  }

  async function refreshCurrentInviteCode(game) {
    const session = state?.session;
    const matchesGame = !session?.gameId || session.gameId === game?.id;
    if (
      !game ||
      !session ||
      !matchesGame ||
      (session.status !== "hosting" && session.status !== "joined")
    ) {
      currentInviteCode = "";
      lastInvitePayloadKey = "";
      if (el.sgInviteCodeText) {
        el.sgInviteCodeText.textContent = "—";
        el.sgInviteCodeText.title = "";
      }
      return;
    }
    const insp = game.inspection;
    const compat = chooseGameCompatibility(insp);
    const directAddr = resolveDirectAddrForInvite(session);
    // Hosting invites:
    // - Porthole mode: only use THIS room's expose shareCode.
    // - Direct mode: keep portholeCode null so friend joins via directAddr.
    let pCode = null;
    let tProvider = null;
    let tTicket = null;
    if (session.status === "hosting") {
      if (wantsIrohTransport()) {
        tProvider = "iroh";
        tTicket =
          tunnelStatus?.provider === "iroh" && tunnelStatus.activeMode === "expose"
            ? tunnelStatus.shareToken || null
            : null;
        if (!tTicket) {
          currentInviteCode = "";
          lastInvitePayloadKey = "";
          if (el.sgInviteCodeText) {
            el.sgInviteCodeText.textContent = "Открываю туннель…";
            el.sgInviteCodeText.title = "";
          }
          return;
        }
      } else if (wantsPortholeTransport()) {
        pCode =
          portholeStatus?.activeMode === "expose"
            ? portholeStatus.shareCode || null
            : null;
        if (!pCode) {
          currentInviteCode = "";
          lastInvitePayloadKey = "";
          if (el.sgInviteCodeText) {
            el.sgInviteCodeText.textContent = "Открываю туннель…";
            el.sgInviteCodeText.title = "";
          }
          return;
        }
      }
    } else {
      pCode = portholeStatus?.shareCode || null;
      if (tunnelStatus?.provider === "iroh" && tunnelStatus.shareToken) {
        tProvider = "iroh";
        tTicket = tunnelStatus.shareToken;
      }
    }
    if (!pCode && !tTicket && !directAddr) {
      currentInviteCode = "";
      lastInvitePayloadKey = "";
      return;
    }
    const payload = {
      v: tTicket ? 2 : 1,
      appId: insp.steamAppId || null,
      gameName: insp.gameName,
      roomName: session.roomName || "Комната",
      portholeCode: pCode,
      directAddr,
      tunnelProvider: tProvider,
      tunnelTicket: tTicket,
      launchMode: compat.mode,
      manifestHash: insp.modManifest?.manifestHash || null,
    };
    const payloadKey = JSON.stringify({
      status: session.status,
      gameId: game.id,
      payload,
    });
    if (payloadKey === lastInvitePayloadKey && currentInviteCode) {
      if (el.sgInviteCodeText) {
        el.sgInviteCodeText.textContent = currentInviteCode;
        el.sgInviteCodeText.title = currentInviteCode;
      }
      return;
    }
    const seq = ++inviteEncodeSeq;
    try {
      const code = await invoke("encode_invite_code", { payload });
      if (seq !== inviteEncodeSeq) return;
      const latestSession = state?.session;
      if (
        !latestSession ||
        (latestSession.gameId && latestSession.gameId !== game.id) ||
        (latestSession.status !== "hosting" && latestSession.status !== "joined")
      ) {
        return;
      }
      lastInvitePayloadKey = payloadKey;
      currentInviteCode = code;
      if (el.sgInviteCodeText) {
        el.sgInviteCodeText.textContent = code;
        el.sgInviteCodeText.title = code;
      }
      if (latestSession.status === "joined") {
        await persistLastSession(game, latestSession, code, pCode, directAddr);
      }
    } catch {
      if (seq !== inviteEncodeSeq) return;
      currentInviteCode = pCode || directAddr || "";
      lastInvitePayloadKey = "";
      if (el.sgInviteCodeText) {
        el.sgInviteCodeText.textContent = currentInviteCode || "—";
        el.sgInviteCodeText.title = currentInviteCode || "";
      }
    }
  }

  async function persistLastSession(game, session, inviteCode, portholeCode, directAddr) {
    if (!session || session.status !== "joined") return;
    const next = {
      gameId: game.id,
      gameName: game.inspection.gameName,
      roomName: session.roomName || "Комната",
      inviteCode: inviteCode || portholeCode || directAddr || "",
      portholeCode: portholeCode || null,
      directAddr: directAddr || null,
      role: "joined",
    };
    const prev = uiSettings.lastSession;
    if (
      prev &&
      prev.gameId === next.gameId &&
      prev.inviteCode === next.inviteCode &&
      prev.portholeCode === next.portholeCode
    ) {
      return;
    }
    uiSettings.lastSession = next;
    try {
      uiSettings = await invoke("save_ui_settings", { newSettings: uiSettings });
      renderReconnectBar();
    } catch {}
  }

  function findGameMatchingInvite(payload, fallbackGameId) {
    const games = state?.games || [];
    if (payload.appId) {
      const byApp = games.find((g) => g.inspection.steamAppId === payload.appId);
      if (byApp) return byApp;
    }
    const targetName = (payload.gameName || "").trim().toLowerCase();
    if (targetName) {
      const byName = games.find((g) => g.inspection.gameName.trim().toLowerCase() === targetName);
      if (byName) return byName;
    }
    if (fallbackGameId) {
      return games.find((g) => g.id === fallbackGameId) || null;
    }
    return null;
  }

  async function stopPortholeBestEffort() {
    if (tunnelStatus?.provider === "iroh" && tunnelStatus.activeMode) {
      try {
        tunnelStatus = await invoke("tunnel_stop");
      } catch {}
    }
    if (portholeStatus?.activeMode) {
      try {
        portholeStatus = await invoke("porthole_stop");
      } catch {}
    }
  }

  async function joinByUniversalCode(rawInput, fallbackGameId) {
    let code = (rawInput || "").trim();
    const deepMatch = code.match(/localmulti:\/\/join\/(LM-[A-Za-z0-9_-]{8,})|(LM-[A-Za-z0-9_-]{8,})/i);
    if (deepMatch) {
      code = deepMatch[1] || deepMatch[2] || code;
    }
    if (/^lm-/i.test(code)) {
      code = "LM-" + code.slice(3);
    }
    if (!code) {
      showError("Вставьте ссылку localmulti://join/…, код LM-… или SHARE_CODE из Porthole.");
      return;
    }
    if (isJoiningCode || isBusyOverlayVisible) return;
    isJoiningCode = true;
    if (el.quickInviteJoinBtn) el.quickInviteJoinBtn.disabled = true;
    if (el.portholeJoinBtn) el.portholeJoinBtn.disabled = true;
    showError("");
    showInfo("");
    showBusyOverlay("Подключение к комнате…", "Проверка кода приглашения…");

    try {
      if (code.startsWith("LM-")) {
        const payload = await invoke("decode_invite_code", { code });
        const matchedGame = findGameMatchingInvite(payload, fallbackGameId);
        if (!matchedGame) {
          throw new Error(
            `Игра «${payload.gameName}» не найдена в библиотеке — сначала добавьте её или нажмите «Найти из магазинов».`
          );
        }
        await openGamePage(matchedGame.id);

        let usedTransport = "прямое подключение";
        if (payload.tunnelTicket && (!payload.tunnelProvider || payload.tunnelProvider === "iroh")) {
          try {
            updateBusyOverlay("Подключение к встроенному P2P-туннелю iroh…");
            tunnelStatus = await invoke("tunnel_connect", {
              provider: "iroh",
              shareToken: payload.tunnelTicket,
              expectedSessionPort: null,
            });
            const sessionEp = tunnelStatus?.endpoints?.session;
            if (!sessionEp) {
              throw new Error("Туннель iroh не выдал локальный порт сессии");
            }
            const { hostIp, sessionPort } = parseHostPort(sessionEp);
            updateBusyOverlay("Отправка запроса на вход в комнату…");
            state = await invoke("join_room", {
              hostIp,
              sessionPort,
              gameId: matchedGame.id,
            });
            usedTransport = "iroh";
            renderPortholeTunnelBar();
          } catch (irohErr) {
            try {
              tunnelStatus = await invoke("tunnel_stop");
            } catch {}
            if (payload.directAddr) {
              appendLog(`Туннель iroh недоступен (${irohErr}) — пробую прямой адрес ${payload.directAddr}`);
              showInfo("Туннель iroh недоступен, пробую прямое подключение по LAN / Radmin VPN…");
              updateBusyOverlay("Туннель iroh недоступен — пробую прямое подключение…");
              try {
                const { hostIp, sessionPort } = parseHostPort(payload.directAddr);
                updateBusyOverlay("Отправка запроса на вход в комнату…");
                state = await invoke("join_room", {
                  hostIp,
                  sessionPort,
                  gameId: matchedGame.id,
                });
                usedTransport = "прямое подключение";
              } catch {
                throw irohErr;
              }
            } else {
              throw irohErr;
            }
          }
        } else if (payload.portholeCode) {
          let expectedSessionPort = 47821;
          if (payload.directAddr && payload.directAddr.includes(":")) {
            const parsedPort = Number.parseInt(payload.directAddr.split(":").pop(), 10);
            if (Number.isInteger(parsedPort) && parsedPort >= 1024 && parsedPort <= 65535) {
              expectedSessionPort = parsedPort;
            }
          }
          try {
            updateBusyOverlay("Подключение к туннелю Porthole… Подождите несколько секунд");
            portholeStatus = await invoke("porthole_connect", {
              shareCode: payload.portholeCode,
              expectedSessionPort,
            });
            if (!portholeStatus.localEndpoint) {
              throw new Error("Porthole не выдал локальный порт туннеля");
            }
            const { hostIp, sessionPort } = parseHostPort(portholeStatus.localEndpoint);
            updateBusyOverlay("Отправка запроса на вход в комнату…");
            state = await invoke("join_room", {
              hostIp,
              sessionPort,
              gameId: matchedGame.id,
            });
            usedTransport = "Porthole";
          } catch (portholeErr) {
            await stopPortholeBestEffort();
            if (payload.directAddr) {
              appendLog(`Туннель Porthole недоступен (${portholeErr}) — пробую прямой адрес ${payload.directAddr}`);
              showInfo("Туннель Porthole недоступен, пробую прямое подключение по LAN / Radmin VPN…");
              updateBusyOverlay("Туннель Porthole недоступен — пробую прямое подключение…");
              try {
                const { hostIp, sessionPort } = parseHostPort(payload.directAddr);
                updateBusyOverlay("Отправка запроса на вход в комнату…");
                state = await invoke("join_room", {
                  hostIp,
                  sessionPort,
                  gameId: matchedGame.id,
                });
                usedTransport = "прямое подключение";
              } catch {
                throw portholeErr;
              }
            } else {
              throw portholeErr;
            }
          }
        } else if (payload.directAddr) {
          await stopPortholeBestEffort();
          const { hostIp, sessionPort } = parseHostPort(payload.directAddr);
          updateBusyOverlay("Отправка запроса на вход в комнату…");
          state = await invoke("join_room", {
            hostIp,
            sessionPort,
            gameId: matchedGame.id,
          });
          usedTransport = "прямое подключение";
          appendLog("Прямое подключение по коду LM-… -> " + payload.directAddr);
        } else {
          throw new Error("В коде приглашения нет ни Porthole, ни прямого адреса");
        }
        // join_room only starts Joining; JoinAccept arrives asynchronously.
        showInfo(
          "Запрос на вход в «" +
            payload.roomName +
            "» отправлен (" +
            matchedGame.inspection.gameName +
            ", " +
            usedTransport +
            ")…"
        );
        appendLog("Вход по коду LM-… в «" + matchedGame.inspection.gameName + "» (" + usedTransport + ")");
        renderAll();
        refreshSaveStatus(matchedGame.id);
        return;
      }

      // Fallback: plain Porthole SHARE_CODE
      const targetGame =
        (fallbackGameId && state?.games?.find((g) => g.id === fallbackGameId)) || getSelectedGame();
      if (!targetGame) {
        throw new Error(
          "Для обычного кода Porthole сначала откройте нужную игру, либо попросите у хоста полный код LM-…"
        );
      }
      try {
        const expectedSessionPort = clampPort(el.sessionPortInput?.value, 47821);
        updateBusyOverlay("Подключение к туннелю Porthole… Подождите несколько секунд");
        portholeStatus = await invoke("porthole_connect", {
          shareCode: code,
          expectedSessionPort,
        });
        if (!portholeStatus.localEndpoint) {
          throw new Error("Porthole не выдал локальный порт туннеля");
        }
        const { hostIp, sessionPort } = parseHostPort(portholeStatus.localEndpoint);
        updateBusyOverlay("Отправка запроса на вход в комнату…");
        state = await invoke("join_room", {
          hostIp,
          sessionPort,
          gameId: targetGame.id,
        });
      } catch (err) {
        await stopPortholeBestEffort();
        throw err;
      }
      appendLog(`Подключён туннель Porthole -> ${portholeStatus.localEndpoint}`);
      renderAll();
    } catch (err) {
      showError(String(err));
    } finally {
      hideBusyOverlay();
      isJoiningCode = false;
      if (el.quickInviteJoinBtn) el.quickInviteJoinBtn.disabled = false;
      if (el.portholeJoinBtn) el.portholeJoinBtn.disabled = false;
    }
  }

  // --- Rendering ---

  function formatPlaytime(totalSecs) {
    const secs = Number(totalSecs) || 0;
    if (secs < 60) return "";
    const mins = Math.floor(secs / 60);
    if (mins < 60) return `${mins} мин`;
    const hours = (secs / 3600).toFixed(1).replace(/\.0$/, "");
    return `${hours} ч`;
  }

  function formatEpochDateShort(epochSecs) {
    if (!epochSecs) return "";
    try {
      const d = new Date(epochSecs * 1000);
      const dd = String(d.getDate()).padStart(2, "0");
      const mo = String(d.getMonth() + 1).padStart(2, "0");
      const hh = String(d.getHours()).padStart(2, "0");
      const mm = String(d.getMinutes()).padStart(2, "0");
      return `${dd}.${mo}, ${hh}:${mm}`;
    } catch {
      return "";
    }
  }

  async function refreshPlayHistory() {
    try {
      playHistory = await invoke("get_play_history");
      renderRepeatBar();
      renderLibraryGrid();
      if (currentView === "game") {
        const g = getSelectedGame();
        if (g) renderSimpleGameView(g);
      }
      if (el.historyModal && !el.historyModal.classList.contains("hidden")) {
        renderHistoryModal();
      }
    } catch {}
  }

  async function refreshSaveSlots(gameId) {
    if (!gameId) return;
    try {
      currentSaveSlots = await invoke("get_save_slots", { gameId });
      renderSimpleSaveBlock();
    } catch {}
  }

  function renderRepeatBar() {
    if (!el.libRepeatBar) return;
    const sessions = playHistory?.sessions || [];
    const last = sessions.find((s) => s.role !== "solo") || sessions[0];
    if (!last || state?.session?.status !== "idle") {
      el.libRepeatBar.classList.add("hidden");
      return;
    }
    el.libRepeatBar.classList.remove("hidden");
    el.libRepeatTitle.textContent = last.gameName || "Игра";
    const parts = [];
    if (last.roomName) parts.push(last.roomName);
    if (last.peers && last.peers.length > 0) parts.push(`с ${last.peers.join(", ")}`);
    const pt = formatPlaytime(last.durationSecs);
    if (pt) parts.push(pt);
    el.libRepeatSub.textContent = parts.join(" · ");
  }

  async function repeatSessionEntry(entry) {
    if (!entry) return;
    const game = (state?.games || []).find((g) => g.id === entry.gameId);
    if (!game) {
      showError(`Игра «${entry.gameName}» не найдена в библиотеке`);
      return;
    }
    if (entry.role === "joined" && entry.inviteCode) {
      await joinByUniversalCode(entry.inviteCode, game.id);
      return;
    }
    await openGamePage(game.id);
    if (el.sgRoomNameInput && entry.roomName && entry.roomName !== "Соло") {
      el.sgRoomNameInput.value = entry.roomName;
    }
    showInfo(`Открыта карточка «${entry.gameName}» — нажмите «Создать комнату и код» для повтора.`);
  }

  function renderHistoryModal() {
    if (!el.histPaneSessions || !el.histPaneFriends) return;
    while (el.histPaneSessions.firstChild) el.histPaneSessions.removeChild(el.histPaneSessions.firstChild);
    while (el.histPaneFriends.firstChild) el.histPaneFriends.removeChild(el.histPaneFriends.firstChild);

    const sessions = playHistory?.sessions || [];
    if (sessions.length === 0) {
      const empty = document.createElement("div");
      empty.className = "muted";
      empty.textContent = "Пока нет завершённых сессий. После игры здесь появятся длительность, участники и кнопка повтора.";
      el.histPaneSessions.appendChild(empty);
    } else {
      for (const s of sessions) {
        const row = document.createElement("div");
        row.className = "history-row";
        const meta = document.createElement("div");
        meta.className = "history-row-meta";
        const title = document.createElement("div");
        title.className = "history-row-title";
        title.textContent = s.gameName;
        const roleBadge = document.createElement("span");
        roleBadge.className = "badge " + (s.role === "hosting" ? "badge-ok" : s.role === "joined" ? "badge-accent" : "badge-muted");
        roleBadge.textContent = s.role === "hosting" ? "Хост" : s.role === "joined" ? "Участник" : "Соло";
        title.appendChild(roleBadge);
        const dur = formatPlaytime(s.durationSecs) || "<1 мин";
        const sub = document.createElement("div");
        sub.className = "history-row-sub mono";
        const parts = [formatEpochDateShort(s.startedEpochSecs), dur];
        if (s.peers?.length) parts.push(`Игроки: ${s.peers.join(", ")}`);
        if (s.saveSlotName) parts.push(`Мир: ${s.saveSlotName}`);
        sub.textContent = parts.join(" · ");
        meta.appendChild(title);
        meta.appendChild(sub);

        const repBtn = document.createElement("button");
        repBtn.type = "button";
        repBtn.className = "btn btn-primary btn-sm";
        repBtn.textContent = "▶ Повторить";
        repBtn.addEventListener("click", () => {
          el.historyModal.classList.add("hidden");
          repeatSessionEntry(s);
        });
        row.appendChild(meta);
        row.appendChild(repBtn);
        el.histPaneSessions.appendChild(row);
      }
    }

    const friends = playHistory?.friends || [];
    if (friends.length === 0) {
      const empty = document.createElement("div");
      empty.className = "muted";
      empty.textContent = "Список друзей формируется локально (Zero-Telemetry), когда вы играете с кем-то в одной комнате.";
      el.histPaneFriends.appendChild(empty);
    } else {
      for (const f of friends) {
        const row = document.createElement("div");
        row.className = "history-row";
        const meta = document.createElement("div");
        meta.className = "history-row-meta";
        const title = document.createElement("div");
        title.className = "history-row-title";
        title.textContent = f.name;
        const cnt = document.createElement("span");
        cnt.className = "badge badge-muted mono";
        cnt.textContent = `Каток: ${f.sessionsTogether || 1}`;
        title.appendChild(cnt);
        const sub = document.createElement("div");
        sub.className = "history-row-sub mono";
        const parts = [];
        if (f.lastGameName) parts.push(`Последняя: ${f.lastGameName}`);
        const dt = formatEpochDateShort(f.lastSeenEpochSecs);
        if (dt) parts.push(dt);
        sub.textContent = parts.join(" · ");
        meta.appendChild(title);
        meta.appendChild(sub);

        const rmBtn = document.createElement("button");
        rmBtn.type = "button";
        rmBtn.className = "btn btn-secondary btn-sm";
        rmBtn.textContent = "Убрать";
        rmBtn.addEventListener("click", async () => {
          try {
            playHistory = await invoke("remove_local_friend", { name: f.name });
            renderHistoryModal();
          } catch {}
        });
        row.appendChild(meta);
        row.appendChild(rmBtn);
        el.histPaneFriends.appendChild(row);
      }
    }
  }

  function renderLibraryGrid() {
    while (el.gamesGrid.firstChild) {
      el.gamesGrid.removeChild(el.gamesGrid.firstChild);
    }

    const games = state?.games || [];
    const rooms = state?.discoveredRooms || [];
    const query = (el.librarySearchInput.value || "").trim().toLowerCase();
    const filtered = query
      ? games.filter((g) => g.inspection.gameName.toLowerCase().includes(query))
      : games;

    el.libraryStats.textContent = `Игр: ${games.length} · Комнат в LAN: ${rooms.length}`;
    el.emptyLibraryHint.classList.toggle("hidden", games.length > 0);

    if (el.libLanRoomsBanner && el.libLanRoomsList && el.libLanRoomsCount) {
      const showBanner = rooms.length > 0 && state?.session?.status === "idle";
      el.libLanRoomsBanner.classList.toggle("hidden", !showBanner);
      el.libLanRoomsCount.textContent = String(rooms.length);
      while (el.libLanRoomsList.firstChild) {
        el.libLanRoomsList.removeChild(el.libLanRoomsList.firstChild);
      }
      if (showBanner) {
        for (const r of rooms) {
          const item = document.createElement("div");
          item.className = "lib-room-item";

          const meta = document.createElement("div");
          meta.className = "lib-room-meta";

          const nameSpan = document.createElement("span");
          nameSpan.className = "lib-room-name";
          nameSpan.textContent = r.roomName;

          const gameBadge = document.createElement("span");
          gameBadge.className = "badge badge-accent";
          gameBadge.textContent = r.gameName;

          const hostSpan = document.createElement("span");
          hostSpan.className = "muted";
          hostSpan.textContent = `Хост: ${r.hostName} · ${r.currentPlayers}/${r.maxPlayers} · ${r.hostIp}:${r.sessionPort}`;

          meta.appendChild(nameSpan);
          meta.appendChild(gameBadge);
          meta.appendChild(hostSpan);

          const joinBtn = document.createElement("button");
          joinBtn.type = "button";
          joinBtn.className = "btn btn-primary btn-sm";
          joinBtn.textContent = "Присоединиться";
          joinBtn.addEventListener("click", async () => {
            showError("");
            showInfo("");
            const matched = games.find(
              (g) =>
                g.id === r.gameId ||
                g.inspection.gameName.toLowerCase() === r.gameName.toLowerCase()
            );
            if (!matched) {
              showError(
                `Игра «${r.gameName}» пока не добавлена в вашу библиотеку — добавьте её или нажмите «Найти из магазинов».`
              );
              return;
            }
            joinBtn.disabled = true;
            joinBtn.textContent = "Вход…";
            try {
              state = await invoke("join_room", {
                hostIp: r.hostIp,
                sessionPort: r.sessionPort,
                gameId: matched.id,
              });
              await openGamePage(matched.id);
              showInfo(`Подключение к комнате «${r.roomName}» (${r.hostName})`);
            } catch (err) {
              showError(String(err));
            } finally {
              joinBtn.disabled = false;
              joinBtn.textContent = "Присоединиться";
            }
          });

          item.appendChild(meta);
          item.appendChild(joinBtn);
          el.libLanRoomsList.appendChild(item);
        }
      }
    }

    for (const game of filtered) {
      const insp = game.inspection;
      const compat = chooseGameCompatibility(insp);
      const card = document.createElement("button");
      card.type = "button";
      card.className = "game-card";
      card.addEventListener("click", () => openGamePage(game.id));

      const coverWrap = document.createElement("div");
      coverWrap.className = "game-cover-wrap";

      const artPath = uiSettings?.customCovers?.[game.id] || insp.artwork?.capsulePath || insp.artwork?.headerPath;
      if (artPath) {
        const img = document.createElement("img");
        img.className = "game-cover-img hidden";
        img.alt = insp.gameName;
        coverWrap.appendChild(img);
        loadArtworkInto(img, artPath);
      } else {
        const fb = document.createElement("div");
        fb.className = "game-cover-fallback";
        const ft = document.createElement("div");
        ft.className = "game-cover-fallback-title";
        ft.textContent = insp.gameName;
        fb.appendChild(ft);
        coverWrap.appendChild(fb);
      }

      const ptLabel = formatPlaytime(playHistory?.gameStats?.[game.id]?.totalSeconds || 0);
      if (ptLabel) {
        const ptPill = document.createElement("span");
        ptPill.className = "game-playtime-pill mono";
        ptPill.textContent = ptLabel;
        coverWrap.appendChild(ptPill);
      }
      if (insp.usesDx12Agility) {
        const techPill = document.createElement("span");
        techPill.className = "game-tech-pill mono";
        techPill.textContent = "DX12";
        coverWrap.appendChild(techPill);
      } else if (String(insp.engine || "").includes("IL2CPP")) {
        const techPill = document.createElement("span");
        techPill.className = "game-tech-pill mono";
        techPill.textContent = "IL2CPP";
        coverWrap.appendChild(techPill);
      }

      const activeRoomsCount = rooms.filter(
        (r) =>
          r.gameId === game.id ||
          r.gameName.toLowerCase() === insp.gameName.toLowerCase()
      ).length;
      if (activeRoomsCount > 0) {
        const pill = document.createElement("span");
        pill.className = "game-room-pill";
        pill.textContent = `LAN: ${activeRoomsCount}`;
        coverWrap.appendChild(pill);
      }

      const compatPill = document.createElement("span");
      compatPill.className = "game-cover-compat";
      compatPill.textContent = compat.shortLabel;
      coverWrap.appendChild(compatPill);

      const body = document.createElement("div");
      body.className = "game-card-body";
      const title = document.createElement("div");
      title.className = "game-card-title";
      title.textContent = insp.gameName;

      const meta = document.createElement("div");
      meta.className = "game-card-meta";
      const eng = document.createElement("span");
      eng.textContent = insp.engine;
      const mods = document.createElement("span");
      mods.textContent = `Моды: ${insp.modManifest.mods.length}`;

      meta.appendChild(eng);
      meta.appendChild(mods);
      body.appendChild(title);
      body.appendChild(meta);
      card.appendChild(coverWrap);
      card.appendChild(body);
      el.gamesGrid.appendChild(card);
    }
  }

  function renderSimpleSaveBlock() {
    if (!el.sgSaveTime) return;
    if (el.chkAsyncCoopRelay) {
      el.chkAsyncCoopRelay.checked = Boolean(uiSettings.asyncCoopRelay);
    }
    if (el.sgSaveSlotSelect) {
      const slots = currentSaveSlots?.slots || [];
      const activeId = currentSaveSlots?.activeSlotId || "default";
      while (el.sgSaveSlotSelect.firstChild) {
        el.sgSaveSlotSelect.removeChild(el.sgSaveSlotSelect.firstChild);
      }
      if (slots.length === 0) {
        const opt = document.createElement("option");
        opt.value = "default";
        opt.textContent = "Основной мир";
        el.sgSaveSlotSelect.appendChild(opt);
      } else {
        for (const sl of slots) {
          const opt = document.createElement("option");
          opt.value = sl.id;
          opt.textContent = sl.name;
          if (sl.id === activeId) opt.selected = true;
          el.sgSaveSlotSelect.appendChild(opt);
        }
      }
      if (el.sgDelSlotBtn) {
        el.sgDelSlotBtn.classList.toggle("hidden", slots.length <= 1);
      }
    }
    const st = currentSaveStatus;
    if (!st) {
      el.sgSaveTime.textContent = "Поиск папки сохранений…";
      el.sgRestoreBtn.disabled = true;
      return;
    }
    const snaps = st.snapshots || [];
    if (snaps.length > 0) {
      const latest = snaps[0];
      el.sgSaveTime.textContent = `Бэкап: ${latest.createdAtDisplay} · ${formatBytes(latest.sizeBytes)}`;
      el.sgRestoreBtn.disabled = false;
    } else if (st.detectedSaveDir) {
      el.sgSaveTime.textContent = "Папка найдена · бэкапов пока 0";
      el.sgRestoreBtn.disabled = true;
    } else {
      el.sgSaveTime.textContent = "Нажмите «Папка…», чтобы указать сейвы";
      el.sgRestoreBtn.disabled = true;
    }
  }

  function renderReconnectBar() {
    if (!el.sgLastSessionText || !el.sgReconnectBtn) return;
    const ls = uiSettings.lastSession;
    if (!ls || !ls.inviteCode) {
      el.sgLastSessionText.textContent = "пока нет";
      el.sgReconnectBtn.disabled = true;
      return;
    }
    const shortCode = ls.inviteCode.length > 20 ? `${ls.inviteCode.slice(0, 18)}…` : ls.inviteCode;
    el.sgLastSessionText.textContent = `${ls.roomName} (${shortCode})`;
    el.sgReconnectBtn.disabled = false;
  }

  function gameHasSteamLaunchChoice(insp) {
    return Boolean(insp && insp.steamAppId);
  }

  function defaultSimpleSteamLaunchMode(insp) {
    if (insp?.hasAntiCheat) return "steam";
    return chooseGameCompatibility(insp).mode === "steam" ? "steam" : "bridge";
  }

  function getSimpleSteamLaunchMode(game) {
    const insp = game.inspection;
    if (insp?.hasAntiCheat) return "steam";
    return simpleSteamLaunchChoices.get(game.id) || defaultSimpleSteamLaunchMode(insp);
  }

  function setSimpleSteamLaunchMode(mode) {
    const game = getSelectedGame();
    if (!game || !gameHasSteamLaunchChoice(game.inspection)) return;
    if (mode === "bridge" && game.inspection.hasAntiCheat) return;
    simpleSteamLaunchChoices.set(game.id, mode);
    if (el.launchModeSelect && lastLaunchModeGameId === game.id) {
      el.launchModeSelect.value = mode;
    }
    renderSimpleGameView(game);
  }

  function renderSimpleSteamLaunchChoice(game) {
    if (!el.sgSteamLaunchBlock) return;
    const insp = game.inspection;
    const visible = gameHasSteamLaunchChoice(insp);
    el.sgSteamLaunchBlock.classList.toggle("hidden", !visible);
    if (!visible) return;
    const mode = getSimpleSteamLaunchMode(game);
    el.sgSteamOnlineBtn.classList.toggle("active", mode === "steam");
    el.sgSteamLanBtn.classList.toggle("active", mode === "bridge");
    el.sgSteamOnlineBtn.setAttribute("aria-pressed", mode === "steam" ? "true" : "false");
    el.sgSteamLanBtn.setAttribute("aria-pressed", mode === "bridge" ? "true" : "false");
    el.sgSteamLanBtn.disabled = Boolean(insp.hasAntiCheat);
    if (el.sgSteamLaunchNote) {
      el.sgSteamLaunchNote.textContent =
        mode === "steam"
          ? "Игра запустится через Steam, как обычно."
          : "Игра запустится напрямую с LAN-мостом, без запуска через Steam.";
    }
  }

  function renderSimpleGameView(game) {
    refreshAchievementsBadge(game);
    const insp = game.inspection;
    const compat = chooseGameCompatibility(insp);
    const mods = insp.modManifest?.mods || [];
    const profile = getModProfileForGame(game.id);

    const customCover = uiSettings?.customCovers?.[game.id] || "";
    const artPath = customCover || insp.artwork?.heroPath || insp.artwork?.headerPath || insp.artwork?.capsulePath;
    loadArtworkInto(el.sgCoverImg, artPath);
    if (el.sgClearCoverBtn) el.sgClearCoverBtn.classList.toggle("hidden", !customCover);
    el.sgTitle.textContent = insp.gameName;

    el.sgModeBadge.className = `badge ${compat.badgeClass}`;
    el.sgModeBadge.textContent = compat.fullLabel;
    el.sgAntiCheatBadge.classList.toggle("hidden", !insp.hasAntiCheat);
    if (el.sgTechBadges) {
      while (el.sgTechBadges.firstChild) el.sgTechBadges.removeChild(el.sgTechBadges.firstChild);
      const addTech = (txt, cls) => {
        const b = document.createElement("span");
        b.className = "badge " + (cls || "badge-muted") + " mono";
        b.textContent = txt;
        el.sgTechBadges.appendChild(b);
      };
      if (insp.engine) addTech(insp.engine.replace("Unity ", ""));
      if (insp.usesDx12Agility) addTech("DX12 Agility SDK", "badge-accent");
      if (insp.steamAppId) addTech(`AppID: ${insp.steamAppId}`);
      const pt = formatPlaytime(playHistory?.gameStats?.[game.id]?.totalSeconds || 0);
      if (pt) addTech(`Наиграно: ${pt}`, "badge-ok");
    }
    renderSimpleSteamLaunchChoice(game);

    el.sgProfileVanillaBtn.classList.toggle("active", profile === "vanilla");
    el.sgProfileCoopBtn.classList.toggle("active", profile === "coop");
    el.sgProfileCoopBtn.textContent = `Кооп · ${mods.length}`;

    if (profile === "vanilla") {
      el.sgModsStatusText.textContent = "✓ Запустится чистая сборка (без модов)";
    } else if (mods.length === 0) {
      el.sgModsStatusText.textContent = "✓ Чистая сборка (модов пока нет)";
    } else {
      el.sgModsStatusText.textContent = `✓ Активна сборка из ${mods.length} мод(ов)`;
    }

    renderSimpleSaveBlock();
    renderReconnectBar();

    const session = state?.session;
    const isThisGameSession = Boolean(
      session && (!session.gameId || session.gameId === game.id)
    );
    const hasOtherGameSession = Boolean(
      session &&
        session.gameId &&
        session.gameId !== game.id &&
        session.status !== "idle"
    );
    const isActive =
      isThisGameSession && (session.status === "hosting" || session.status === "joined");
    const isReconnecting = isThisGameSession && session?.status === "reconnecting";
    const isRoomVisible = Boolean(isActive || isReconnecting);
    const isRunning = isGameCurrentlyRunning(game.id);
    const isJoinedThisGame = Boolean(isThisGameSession && session?.status === "joined");
    if (el.sgLaunchBtn) {
      if (isRunning && isJoinedThisGame) {
        el.sgLaunchBtn.textContent = "▶ Присоединиться к хосту";
      } else if (isRunning) {
        el.sgLaunchBtn.textContent = "Игра запущена";
      } else if (isJoinedThisGame) {
        el.sgLaunchBtn.textContent = "▶ Запустить и войти к хосту";
      } else {
        el.sgLaunchBtn.textContent = "▶ Запустить игру";
      }
    }
    if (el.sgJoinHostLobbyBtn) {
      el.sgJoinHostLobbyBtn.textContent = isRunning
        ? "▶ Присоединиться к хосту"
        : "▶ Войти в лобби хоста";
    }
    const isModsOk =
      profile === "vanilla" ||
      !isActive ||
      session.status === "hosting" ||
      !session.modDiff ||
      session.modDiff.isCompatible;

    el.sgStepRoom.classList.toggle("done", Boolean(isActive));
    el.sgStepRoom.classList.toggle("active", !isActive);
    el.sgStepRoomText.textContent = hasOtherGameSession
      ? "1. Активна комната другой игры"
      : isReconnecting
        ? "1. Переподключение…"
        : isActive
          ? "1. Комната готова ✓"
          : "1. Создайте или войдите";

    el.sgStepMods.classList.toggle("done", Boolean(isActive && isModsOk));
    el.sgStepMods.classList.toggle("active", Boolean(isActive && !isModsOk));
    el.sgStepModsText.textContent =
      isActive && !isModsOk ? "2. Нужна синхронизация" : `2. Моды (${mods.length}) ✓`;

    el.sgStepPlay.classList.toggle("active", Boolean(isActive && isModsOk));

    el.sgIdleCard.classList.toggle("hidden", isRoomVisible);
    el.sgActiveCard.classList.toggle("hidden", !isRoomVisible);
    el.sgPeersCard.classList.toggle("hidden", !isActive);
    if (el.sgChatCard) {
      el.sgChatCard.classList.toggle("hidden", !isActive);
      if (isActive) renderRoomChat(session);
    }

    if (!isRoomVisible) {
      workshopSyncState = { ready: 0, total: 0, downloading: false, currentTitle: "" };
      if (el.sgReconnectBanner) el.sgReconnectBanner.classList.add("hidden");
      if (el.sgSharedSaveBanner) el.sgSharedSaveBanner.classList.add("hidden");
      if (el.sgSharedBridgeBanner) el.sgSharedBridgeBanner.classList.add("hidden");
      if (el.sgHostLobbyBanner) el.sgHostLobbyBanner.classList.add("hidden");
      renderSimpleLanRooms(game);
      return;
    }

    el.sgActiveRoomName.textContent = `Комната: ${session.roomName || "Локальная"}`;
    if (isReconnecting) {
      el.sgActiveSubInfo.textContent = "Поиск хоста и восстановление связи…";
      el.sgActiveRoleBadge.className = "badge badge-warn";
      el.sgActiveRoleBadge.textContent = "Переподключение";
      el.sgLeaveCloseBtn.textContent = "Отменить";
      if (el.sgShareSaveBtn) el.sgShareSaveBtn.classList.add("hidden");
      if (el.sgReconnectBanner) {
        el.sgReconnectBanner.classList.remove("hidden");
        el.sgReconnectBannerText.textContent =
          session.errorMessage || "Потеряна связь с хостом — идёт авто-переподключение…";
      }
      if (el.sgSharedSaveBanner) el.sgSharedSaveBanner.classList.add("hidden");
      if (el.sgSharedBridgeBanner) el.sgSharedBridgeBanner.classList.add("hidden");
      if (el.sgHostLobbyBanner) el.sgHostLobbyBanner.classList.add("hidden");
      if (el.sgSyncBanner) el.sgSyncBanner.classList.add("hidden");
      return;
    }

    if (el.sgReconnectBanner) el.sgReconnectBanner.classList.add("hidden");
    let tunnelLabel;
    if (tunnelStatus?.provider === "iroh" && tunnelStatus.activeMode === "expose") {
      const kind = tunnelStatus.connectionKind === "direct_p2p" ? "P2P" : "Relay";
      const rtt = typeof tunnelStatus.rttMs === "number" ? ` · ${tunnelStatus.rttMs} мс` : "";
      tunnelLabel = `Встроенный P2P-туннель iroh (${kind}${rtt}) · Авто-реконнект активен`;
    } else if (tunnelStatus?.provider === "iroh" && tunnelStatus.activeMode === "connect") {
      const kind = tunnelStatus.connectionKind === "direct_p2p" ? "P2P" : "Relay";
      const rtt = typeof tunnelStatus.rttMs === "number" ? ` · ${tunnelStatus.rttMs} мс` : "";
      tunnelLabel = `Подключён через iroh (${kind}${rtt}) · Авто-реконнект активен`;
    } else if (portholeStatus?.activeMode === "expose") {
      tunnelLabel = "Туннель Porthole поднят · Авто-реконнект активен";
    } else if (portholeStatus?.activeMode === "connect") {
      tunnelLabel = "Подключён через Porthole · Авто-реконнект активен";
    } else if (wantsIrohTransport()) {
      tunnelLabel = "Встроенный P2P-туннель iroh · ожидание запуска";
    } else if (!wantsPortholeTransport()) {
      const a = pickDirectInviteAdapter();
      tunnelLabel = a?.ip
        ? ("Прямое подключение · " + friendlyAdapterTitle(a) + " · Авто-реконнект активен")
        : "Прямое подключение (LAN / VPN) · Авто-реконнект активен";
    } else {
      tunnelLabel = "Локальная сеть / Radmin VPN · Авто-реконнект активен";
    }
    const wsOffers = session.sharedWorkshop || [];
    if (session.status === "hosting" && wsOffers.length > 0) {
      tunnelLabel += ` · Раздача паков: ${wsOffers.length}`;
    } else if (session.status === "joined" && wsOffers.length > 0) {
      if (workshopSyncState.downloading) {
        tunnelLabel += ` · Паки: ${workshopSyncState.ready}/${workshopSyncState.total} (загрузка…)`;
      } else if (workshopSyncState.total > 0) {
        tunnelLabel += ` · Паки: ${workshopSyncState.ready}/${workshopSyncState.total} готовы`;
      } else {
        tunnelLabel += ` · Паки хоста: ${wsOffers.length}`;
      }
    }
    el.sgActiveSubInfo.textContent = tunnelLabel;

    const peers = session.peers || [];
    el.sgActiveRoleBadge.className =
      "badge " + (session.status === "hosting" ? "badge-ok" : "badge-accent");
    el.sgActiveRoleBadge.textContent =
      (session.status === "hosting" ? "Хост" : "Участник") +
      ` · ${peers.length} / ${session.maxPlayers}`;
    el.sgLeaveCloseBtn.textContent = session.status === "hosting" ? "Закрыть" : "Выйти";
    if (el.sgShareSaveBtn) {
      el.sgShareSaveBtn.classList.toggle("hidden", session.status !== "hosting");
    }

    refreshCurrentInviteCode(game);

    if (el.sgSharedSaveBanner) {
      if (session.status === "joined" && session.sharedSave) {
        el.sgSharedSaveBanner.classList.remove("hidden");
        el.sgSharedSaveText.textContent = `Хост поделился миром (${formatBytes(session.sharedSave.sizeBytes || 0)} · ${session.sharedSave.createdAtDisplay})`;
      } else {
        el.sgSharedSaveBanner.classList.add("hidden");
      }
    }

    if (el.sgSharedBridgeBanner && el.sgSharedBridgeText) {
      const missingBridge = pickMissingSharedBridge(session);
      if (missingBridge) {
        el.sgSharedBridgeBanner.classList.remove("hidden");
        el.sgSharedBridgeText.textContent = `У хоста есть готовый ${missingBridge.label} (${formatBytes(missingBridge.offer.sizeBytes || 0)}) — скачать по P2P без GitHub`;
      } else {
        el.sgSharedBridgeBanner.classList.add("hidden");
      }
    }

    if (el.sgHostLobbyBanner && el.sgHostLobbyText) {
      if (session.status === "joined" && session.gameLobbyId) {
        el.sgHostLobbyBanner.classList.remove("hidden");
        el.sgHostLobbyText.textContent = `Хост открыл игровое лобби (${session.gameLobbyId}) — вход напрямую без Shift+Tab`;
      } else {
        el.sgHostLobbyBanner.classList.add("hidden");
      }
    }

    if (el.sgActiveHint) {
      el.sgActiveHint.textContent =
        session.status === "hosting"
          ? session.gameLobbyId
            ? `Игровое лобби хоста (${session.gameLobbyId}) передано в комнату — друзья могут войти в 1 клик без Shift+Tab.`
            : "Создайте лобби внутри игры — его ID автоматически передастся друзьям для входа без Shift+Tab."
          : session.gameLobbyId
            ? "Нажмите «▶ Войти в лобби хоста» (или «▶ Запустить игру») — игра откроется сразу с подключением к лобби."
            : "Ждём, пока хост создаст лобби в игре (или используйте внутриигровой список / Shift+Tab).";
    }

    // Sync banner inside Simple Mode
    if (session.status === "joined" && session.modDiff && !session.modDiff.isCompatible) {
      el.sgSyncBanner.classList.remove("hidden");
      el.sgSyncBannerText.textContent = "Отличия модов: " + formatModDiffDetail(session.modDiff);
      const canSync =
        Boolean(session.modSyncPort) &&
        (session.modDiff.missingOnClient.length > 0 ||
          session.modDiff.versionMismatch.length > 0);
      el.sgSyncModsBtn.classList.toggle("hidden", !canSync);
    } else {
      el.sgSyncBanner.classList.add("hidden");
    }

    // Peer tiles & Ready Check toolbar
    el.sgPeersCount.textContent = `${peers.length} / ${session.maxPlayers}`;
    const allOk = peers.every((p) => p.isHost || p.modDiff?.isCompatible !== false);
    const readyCount = peers.filter((p) => p.preflight?.ready).length;
    el.sgPeersCompatBadge.className = "badge " + (allOk ? "badge-ok" : "badge-warn");
    el.sgPeersCompatBadge.textContent = allOk ? "Все сборки совместимы" : "Есть отличия модов";

    if (el.sgReadyBtn) {
      el.sgReadyBtn.classList.toggle("btn-success", localPeerReady);
      el.sgReadyBtn.classList.toggle("btn-secondary", !localPeerReady);
      el.sgReadyBtn.textContent = localPeerReady ? "✓ Я готов" : "Готов";
    }
    if (el.sgAutoJoinWrap) {
      el.sgAutoJoinWrap.classList.toggle("hidden", session.status !== "joined");
    }
    if (el.sgSyncStartBtn) {
      el.sgSyncStartBtn.classList.toggle("hidden", session.status !== "hosting");
      el.sgSyncStartBtn.textContent = `▶ Синхронный старт (${readyCount}/${peers.length})`;
    }

    const hostPeer = peers.find((x) => x.isHost);
    const hostFp = hostPeer?.preflight?.exeFingerprint || "";
    const hostSz = hostPeer?.preflight?.exeSizeBytes || 0;

    while (el.sgPeersGrid.firstChild) {
      el.sgPeersGrid.removeChild(el.sgPeersGrid.firstChild);
    }
    for (const p of peers) {
      const tile = document.createElement("div");
      tile.className = "peer-tile";

      const top = document.createElement("div");
      top.className = "peer-tile-top";
      const nameWrap = document.createElement("div");
      nameWrap.className = "peer-tile-name";
      const dot = document.createElement("span");
      dot.className = "status-dot " + (p.preflight?.ready ? "dot-ok" : "dot-warn");
      const nameTxt = document.createElement("span");
      nameTxt.textContent = p.playerName;
      nameWrap.appendChild(dot);
      nameWrap.appendChild(nameTxt);

      const rightWrap = document.createElement("div");
      rightWrap.className = "peer-badges-right";
      rightWrap.appendChild(makePingPill(p.pingMs));
      const roleBadge = document.createElement("span");
      roleBadge.className = "badge " + (p.isHost ? "badge-accent" : "badge-muted");
      roleBadge.textContent = p.isHost ? "Хост" : "Друг";
      rightWrap.appendChild(roleBadge);
      top.appendChild(nameWrap);
      top.appendChild(rightWrap);

      const addrSub = document.createElement("div");
      addrSub.className = "muted";
      addrSub.textContent = p.isHost ? "Локальный узел" : `Сеть: ${p.addr}`;

      const preflightRow = document.createElement("div");
      preflightRow.className = "peer-preflight-row";

      const rBadge = document.createElement("span");
      rBadge.className = "badge " + (p.preflight?.ready ? "badge-ok" : "badge-muted");
      rBadge.textContent = p.preflight?.ready ? "✓ Готов" : "Не готов";
      preflightRow.appendChild(rBadge);

      if (p.preflight?.exeFingerprint) {
        const exeSame =
          !hostFp || (p.preflight.exeFingerprint === hostFp && p.preflight.exeSizeBytes === hostSz);
        const eBadge = document.createElement("span");
        eBadge.className = "badge " + (exeSame ? "badge-ok" : "badge-warn");
        eBadge.textContent = exeSame ? "Версия .exe OK" : "⚠ Разные .exe";
        preflightRow.appendChild(eBadge);
      }

      if (p.preflight) {
        const bBadge = document.createElement("span");
        bBadge.className = "badge " + (p.preflight.bridgeReady ? "badge-ok" : "badge-warn");
        bBadge.textContent = p.preflight.bridgeReady ? "Мост OK" : "Нет моста";
        preflightRow.appendChild(bBadge);
      }

      const mBadge = document.createElement("span");
      if (p.isHost) {
        mBadge.className = "badge badge-ok";
        mBadge.textContent = `Моды: ${mods.length}/${mods.length} OK`;
      } else {
        const info = formatModDiffSummary(p.modDiff);
        mBadge.className = `badge ${info.badgeClass}`;
        mBadge.textContent = `Моды: ${info.text}`;
      }
      preflightRow.appendChild(mBadge);

      tile.appendChild(top);
      tile.appendChild(addrSub);
      tile.appendChild(preflightRow);
      tile.addEventListener("contextmenu", (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        if (!isBusyOverlayVisible) {
          openPeerContextMenu(p, ev.clientX, ev.clientY);
        }
      });

      el.sgPeersGrid.appendChild(tile);
    }
  }

  function renderSimpleLanRooms(selectedGame) {
    while (el.sgLanRoomsList.firstChild) {
      el.sgLanRoomsList.removeChild(el.sgLanRoomsList.firstChild);
    }
    const allRooms = state?.discoveredRooms || [];
    const rooms = allRooms.filter(
      (r) =>
        r.gameId === selectedGame.id ||
        r.gameName.toLowerCase() === selectedGame.inspection.gameName.toLowerCase()
    );
    if (rooms.length === 0) {
      const empty = document.createElement("div");
      empty.className = "muted";
      empty.textContent = "Локальных комнат не найдено — вставьте код приглашения выше.";
      el.sgLanRoomsList.appendChild(empty);
      return;
    }
    for (const room of rooms) {
      const row = document.createElement("div");
      row.className = "sg-lan-item";
      const left = document.createElement("span");
      left.textContent = `${room.roomName} · ${room.hostName} (${room.currentPlayers}/${room.maxPlayers})`;
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "btn btn-primary btn-compact";
      btn.textContent = "Войти";
      btn.addEventListener("click", async () => {
        showError("");
        try {
          state = await invoke("join_room", {
            hostIp: room.hostIp,
            sessionPort: room.sessionPort,
            gameId: selectedGame.id,
          });
          renderAll();
        } catch (err) {
          showError(String(err));
        }
      });
      row.appendChild(left);
      row.appendChild(btn);
      el.sgLanRoomsList.appendChild(row);
    }
  }

  function renderGameDetail() {
    const game = getSelectedGame();
    if (!game) {
      setView("library");
      return;
    }

    renderSimpleGameView(game);

    const insp = game.inspection;
    const bgPath = insp.artwork?.heroPath || insp.artwork?.headerPath;
    loadArtworkInto(el.heroBgImg, bgPath);

    el.heroTitle.classList.remove("hidden");
    el.heroTitle.textContent = insp.gameName;
    if (insp.artwork?.logoPath) {
      const targetGameId = game.id;
      loadArtworkInto(el.heroLogoImg, insp.artwork.logoPath).then((loaded) => {
        if (selectedGameId === targetGameId) {
          el.heroTitle.classList.toggle("hidden", loaded);
        }
      });
    } else {
      el.heroLogoImg.classList.add("hidden");
      el.heroLogoImg.removeAttribute("src");
    }

    el.heroEngineBadge.textContent = insp.engine;
    if (insp.steamAppId) {
      el.heroAppIdBadge.textContent = `AppID ${insp.steamAppId}`;
      el.heroAppIdBadge.classList.remove("hidden");
    } else {
      el.heroAppIdBadge.classList.add("hidden");
    }
    el.heroStackBadge.textContent =
      insp.networkingStack.length > 0 ? insp.networkingStack.join(" · ") : "Singleplayer";
    el.heroAntiCheatBadge.classList.toggle("hidden", !insp.hasAntiCheat);
    el.heroModeLine.textContent = insp.recommendedMode;

    if (el.launchModeSelect) {
      const steamOpt = el.launchModeSelect.querySelector('option[value="steam"]');
      const bridgeOpt = el.launchModeSelect.querySelector('option[value="bridge"]');
      if (steamOpt) steamOpt.disabled = !insp.steamAppId;
      if (bridgeOpt) bridgeOpt.disabled = Boolean(insp.hasAntiCheat);
      if (lastLaunchModeGameId !== game.id) {
        el.launchModeSelect.value = chooseGameCompatibility(insp).mode;
        lastLaunchModeGameId = game.id;
      }
    }

    const mods = insp.modManifest.mods || [];
    el.tabModsCount.textContent = String(mods.length);

    while (el.modsTableBody.firstChild) {
      el.modsTableBody.removeChild(el.modsTableBody.firstChild);
    }
    el.noModsHint.classList.toggle("hidden", mods.length > 0);
    for (const m of mods) {
      const tr = document.createElement("tr");
      const tdPath = document.createElement("td");
      tdPath.className = "mono";
      tdPath.textContent = m.relativePath;

      const tdSrc = document.createElement("td");
      const srcBadge = document.createElement("span");
      srcBadge.className = "badge " + (m.source === "localmulti" ? "badge-ok" : "badge-muted");
      srcBadge.textContent = m.source === "localmulti" ? "LocalMulti" : "Папка игры";
      tdSrc.appendChild(srcBadge);

      const tdSize = document.createElement("td");
      tdSize.textContent = formatBytes(m.sizeBytes || 0);

      const tdHash = document.createElement("td");
      tdHash.className = "mono muted";
      tdHash.textContent = m.sha256.slice(0, 16);

      tr.appendChild(tdPath);
      tr.appendChild(tdSrc);
      tr.appendChild(tdSize);
      tr.appendChild(tdHash);
      el.modsTableBody.appendChild(tr);
    }

    el.diagDir.textContent = insp.gameDir;
    el.diagExe.textContent = insp.executablePath;
    el.diagEngine.textContent = insp.engine;
    el.diagAppId.textContent = insp.steamAppId || "Не определён";
    el.diagStack.textContent =
      insp.networkingStack.length > 0 ? insp.networkingStack.join(", ") : "Не обнаружен";
    el.diagAntiCheat.textContent = insp.hasAntiCheat ? "Обнаружен (мост отключён)" : "Не обнаружен";
    el.diagManifestHash.textContent = insp.modManifest.manifestHash;

    if (bridgesStatus) {
      el.diagBridgeDll.textContent = bridgesStatus.bridgeDllReady
        ? bridgesStatus.bridgeDllPath
        : "Не найден";
      el.diagSteamBridgeDir.textContent =
        bridgesStatus.steamBridgeDir +
        (bridgesStatus.steamBridgePresent ? " (готов)" : " (не установлен)");
      if (el.diagEosBridgeDir) {
        el.diagEosBridgeDir.textContent =
          (bridgesStatus.eosBridgeDir || "") +
          (bridgesStatus.eosBridgePresent ? " (готов)" : " (не установлен — ручной импорт)");
      }
      if (el.diagPhotonStatus) {
        el.diagPhotonStatus.textContent = photonStatus?.running
          ? `Активен (UDP ${photonStatus.nameserverPort}/${photonStatus.masterPort}/${photonStatus.gamePort})`
          : "Встроен в LocalMulti · готов (UDP 5058/5055/5056)";
      }
      if (el.diagBepInExDir) {
        el.diagBepInExDir.textContent =
          (bridgesStatus.bepinexLoaderDir || "") +
          (bridgesStatus.bepinexLoaderPresent ? " (готов)" : " (не установлен)");
      }
      if (el.installSteamBridgeBtn && !el.installSteamBridgeBtn.disabled) {
        el.installSteamBridgeBtn.textContent = bridgesStatus.steamBridgePresent
          ? "Обновить Steam"
          : "Авто Steam";
      }
    }
    el.diagPortholePath.textContent =
      portholeStatus?.exePath || "Не найден (можно указать вручную)";

    const isRunningPro = isGameCurrentlyRunning(game.id);
    const isJoinedPro = Boolean(
      state?.session &&
        state.session.status === "joined" &&
        (!state.session.gameId || state.session.gameId === game.id)
    );
    if (el.launchGameBtn) {
      if (isRunningPro && isJoinedPro) {
        el.launchGameBtn.textContent = "Присоединиться к хосту";
      } else if (isRunningPro) {
        el.launchGameBtn.textContent = "Игра запущена";
      } else if (isJoinedPro) {
        el.launchGameBtn.textContent = "Запустить и войти к хосту";
      } else {
        el.launchGameBtn.textContent = "Запустить игру";
      }
    }
    if (el.joinHostLobbyBtnPro) {
      el.joinHostLobbyBtnPro.textContent = isRunningPro
        ? "▶ Присоединиться к хосту"
        : "▶ Войти в лобби хоста";
    }

    renderSession(game);
  }

  function renderSession(game) {
    const session = state?.session;
    if (!session) return;

    const isThisGameSession = !session.gameId || session.gameId === game.id;
    const isActive =
      isThisGameSession && (session.status === "hosting" || session.status === "joined");
    const isReconnecting = isThisGameSession && session.status === "reconnecting";
    const isRoomVisible = isActive || isReconnecting;

    if (!session.errorMessage) {
      lastShownSessionError = "";
    } else if (!isReconnecting && session.errorMessage !== lastShownSessionError) {
      lastShownSessionError = session.errorMessage;
      showError(session.errorMessage);
    }

    el.sessionIdleView.classList.toggle("hidden", isRoomVisible);
    el.sessionActiveView.classList.toggle("hidden", !isRoomVisible);

    if (!isRoomVisible) {
      if (el.reconnectBannerPro) el.reconnectBannerPro.classList.add("hidden");
      if (el.sharedSaveBannerPro) el.sharedSaveBannerPro.classList.add("hidden");
      if (el.sharedBridgeBannerPro) el.sharedBridgeBannerPro.classList.add("hidden");
      if (el.hostLobbyBannerPro) el.hostLobbyBannerPro.classList.add("hidden");
      el.hostRoomBtn.textContent =
        session.status === "joining" ? "Подключение…" : "Создать комнату";
      renderDiscoveredRooms(game);
      return;
    }

    el.activeRoomName.textContent = session.roomName || "Комната";
    el.activeRoomAddr.textContent = resolveDirectAddrForInvite(session) || "";

    if (isReconnecting) {
      el.activeRoleBadge.className = "badge badge-warn";
      el.activeRoleBadge.textContent = "Переподключение";
      el.leaveOrCloseBtn.textContent = "Отменить переподключение";
      if (el.copyInviteBtnPro) el.copyInviteBtnPro.classList.add("hidden");
      if (el.shareSaveBtnPro) el.shareSaveBtnPro.classList.add("hidden");
      el.portholeExposeBtn.classList.add("hidden");
      el.portholeStopBtn.classList.add("hidden");
      el.portholeShareBanner.classList.add("hidden");
      el.modDiffBanner.classList.add("hidden");
      el.syncModsBtn.classList.add("hidden");
      if (el.sharedSaveBannerPro) el.sharedSaveBannerPro.classList.add("hidden");
      if (el.sharedBridgeBannerPro) el.sharedBridgeBannerPro.classList.add("hidden");
      if (el.hostLobbyBannerPro) el.hostLobbyBannerPro.classList.add("hidden");
      if (el.reconnectBannerPro) {
        el.reconnectBannerPro.classList.remove("hidden");
        el.reconnectBannerTextPro.textContent =
          session.errorMessage || "Потеряна связь с хостом — идёт переподключение…";
      }
      el.peersCount.textContent = `0/${session.maxPlayers}`;
      while (el.peersTableBody.firstChild) {
        el.peersTableBody.removeChild(el.peersTableBody.firstChild);
      }
      return;
    }

    if (el.reconnectBannerPro) el.reconnectBannerPro.classList.add("hidden");

    el.activeRoleBadge.className =
      "badge " + (session.status === "hosting" ? "badge-ok" : "badge-warn");
    el.activeRoleBadge.textContent = session.status === "hosting" ? "Хост" : "Клиент";
    el.leaveOrCloseBtn.textContent =
      session.status === "hosting" ? "Закрыть комнату" : "Выйти из комнаты";

    const hasActiveTunnel =
      Boolean(portholeStatus?.activeMode) ||
      Boolean(tunnelStatus?.provider === "iroh" && tunnelStatus.activeMode);
    if (el.copyLinkBtnPro) {
      el.copyLinkBtnPro.classList.remove("hidden");
    }
    if (el.copyInviteBtnPro) {
      el.copyInviteBtnPro.classList.remove("hidden");
    }
    if (el.shareSaveBtnPro) {
      el.shareSaveBtnPro.classList.toggle("hidden", session.status !== "hosting");
    }
    el.portholeExposeBtn.classList.toggle(
      "hidden",
      session.status !== "hosting" || hasActiveTunnel
    );
    el.portholeStopBtn.classList.toggle("hidden", !hasActiveTunnel);

    if (portholeStatus?.activeMode === "expose" && portholeStatus.shareCode) {
      el.portholeShareCodeText.textContent = portholeStatus.shareCode;
      el.portholeShareBanner.classList.remove("hidden");
    } else {
      el.portholeShareBanner.classList.add("hidden");
    }

    if (el.sharedSaveBannerPro) {
      if (session.status === "joined" && session.sharedSave) {
        el.sharedSaveBannerPro.classList.remove("hidden");
        el.sharedSaveTextPro.textContent = `Хост поделился миром (${formatBytes(session.sharedSave.sizeBytes || 0)} · ${session.sharedSave.createdAtDisplay})`;
      } else {
        el.sharedSaveBannerPro.classList.add("hidden");
      }
    }

    if (el.sharedBridgeBannerPro && el.sharedBridgeTextPro) {
      const missingBridge = pickMissingSharedBridge(session);
      if (missingBridge) {
        el.sharedBridgeBannerPro.classList.remove("hidden");
        el.sharedBridgeTextPro.textContent = `У хоста есть готовый ${missingBridge.label} (${formatBytes(missingBridge.offer.sizeBytes || 0)}) — скачать по P2P без GitHub`;
      } else {
        el.sharedBridgeBannerPro.classList.add("hidden");
      }
    }

    if (el.hostLobbyBannerPro && el.hostLobbyTextPro) {
      if (session.status === "joined" && session.gameLobbyId) {
        el.hostLobbyBannerPro.classList.remove("hidden");
        el.hostLobbyTextPro.textContent = `Хост открыл игровое лобби (${session.gameLobbyId}) — вход напрямую (+connect_lobby)`;
      } else {
        el.hostLobbyBannerPro.classList.add("hidden");
      }
    }

    if (session.status === "joined" && session.modDiff) {
      el.modDiffBanner.classList.remove("hidden", "alert-ok", "alert-warn");
      if (session.modDiff.isCompatible) {
        el.modDiffBanner.classList.add("alert-ok");
        el.modDiffText.textContent = "Список модов полностью совпадает с хостом.";
        el.syncModsBtn.classList.add("hidden");
      } else {
        el.modDiffBanner.classList.add("alert-warn");
        el.modDiffText.textContent = "Отличия модов: " + formatModDiffDetail(session.modDiff);
        const canSync =
          Boolean(session.modSyncPort) &&
          (session.modDiff.missingOnClient.length > 0 ||
            session.modDiff.versionMismatch.length > 0);
        el.syncModsBtn.classList.toggle("hidden", !canSync);
      }
    } else {
      el.modDiffBanner.classList.add("hidden");
      el.syncModsBtn.classList.add("hidden");
    }

    const peers = session.peers || [];
    el.peersCount.textContent = `${peers.length}/${session.maxPlayers}`;
    while (el.peersTableBody.firstChild) {
      el.peersTableBody.removeChild(el.peersTableBody.firstChild);
    }
    for (const p of peers) {
      const tr = document.createElement("tr");
      const tdName = document.createElement("td");
      tdName.textContent = p.playerName;
      const tdAddr = document.createElement("td");
      tdAddr.className = "mono";
      tdAddr.textContent = p.addr;
      const tdPing = document.createElement("td");
      tdPing.appendChild(makePingPill(p.pingMs));
      const tdRole = document.createElement("td");
      tdRole.textContent = p.isHost ? "Хост" : "Игрок";
      const tdMods = document.createElement("td");
      if (p.isHost) {
        const b = document.createElement("span");
        b.className = "badge badge-ok";
        b.textContent = "Эталон";
        tdMods.appendChild(b);
      } else {
        const info = formatModDiffSummary(p.modDiff);
        const b = document.createElement("span");
        b.className = `badge ${info.badgeClass}`;
        b.textContent = info.text;
        tdMods.appendChild(b);
      }
      tr.appendChild(tdName);
      tr.appendChild(tdAddr);
      tr.appendChild(tdPing);
      tr.appendChild(tdRole);
      tr.appendChild(tdMods);
      el.peersTableBody.appendChild(tr);
    }
  }

  function renderDiscoveredRooms(selectedGame) {
    while (el.roomsTableBody.firstChild) {
      el.roomsTableBody.removeChild(el.roomsTableBody.firstChild);
    }

    const allRooms = state?.discoveredRooms || [];
    const rooms = allRooms.filter(
      (r) =>
        r.gameId === selectedGame.id ||
        r.gameName.toLowerCase() === selectedGame.inspection.gameName.toLowerCase()
    );
    el.noRoomsHint.classList.toggle("hidden", rooms.length > 0);

    for (const room of rooms) {
      const tr = document.createElement("tr");

      const tdRoom = document.createElement("td");
      tdRoom.textContent = `${room.roomName} (${room.hostName})`;

      const tdAddr = document.createElement("td");
      tdAddr.className = "mono";
      tdAddr.textContent = `${room.hostIp}:${room.sessionPort}`;

      const tdPlayers = document.createElement("td");
      tdPlayers.textContent = `${room.currentPlayers}/${room.maxPlayers}`;

      const tdMods = document.createElement("td");
      const info = formatModDiffSummary(room.modDiff);
      const b = document.createElement("span");
      b.className = `badge ${info.badgeClass}`;
      b.textContent = info.text;
      tdMods.appendChild(b);

      const tdAction = document.createElement("td");
      const joinBtn = document.createElement("button");
      joinBtn.type = "button";
      joinBtn.className = "btn btn-primary btn-sm";
      joinBtn.textContent = "Войти";
      joinBtn.addEventListener("click", async () => {
        showError("");
        try {
          state = await invoke("join_room", {
            hostIp: room.hostIp,
            sessionPort: room.sessionPort,
            gameId: selectedGame.id,
          });
          renderAll();
        } catch (err) {
          showError(String(err));
        }
      });
      tdAction.appendChild(joinBtn);

      tr.appendChild(tdRoom);
      tr.appendChild(tdAddr);
      tr.appendChild(tdPlayers);
      tr.appendChild(tdMods);
      tr.appendChild(tdAction);
      el.roomsTableBody.appendChild(tr);
    }
  }

  function renderAll() {
    if (!state) return;
    const pName = state.playerName || "";
    if (document.activeElement !== el.playerNameInput) {
      el.playerNameInput.value = pName;
    }
    if (el.simplePlayerNameInput && document.activeElement !== el.simplePlayerNameInput) {
      el.simplePlayerNameInput.value = pName;
    }
    el.loopbackCheck.checked = Boolean(state.localLoopbackDiscovery);
    if (state.bindIp && Array.from(el.adapterSelect.options).some((o) => o.value === state.bindIp)) {
      el.adapterSelect.value = state.bindIp;
    }
    renderTransportSelectors();
    renderPortholePill();
    renderLibraryGrid();
    if (el.statusDiscoveryPort && state.discoveryPort) {
      el.statusDiscoveryPort.textContent = String(state.discoveryPort);
    }
    if (el.statusModLib && modLibraryDir) {
      el.statusModLib.textContent = `Библиотека модов: ${modLibraryDir}`;
    }
    if (currentView === "game") {
      renderGameDetail();
    }
  }

  // --- Settings & Manual Palette Studio ---

  function setSettingsTab(tab) {
    activeSettingsTab = tab;
    el.setNavAppearance.classList.toggle("active", tab === "appearance");
    el.setNavTray.classList.toggle("active", tab === "tray");
    el.setNavNetwork.classList.toggle("active", tab === "network");
    el.setTabAppearance.classList.toggle("hidden", tab !== "appearance");
    el.setTabTray.classList.toggle("hidden", tab !== "tray");
    el.setTabNetwork.classList.toggle("hidden", tab !== "network");
    el.paletteFooterActions.classList.toggle("hidden", tab !== "appearance");
    if (tab === "network") {
      refreshFirewallStatus();
    }
  }

  function renderSettingsModalControls() {
    if (!draftSettings) return;
    const isPro = draftSettings.uiMode === "pro";
    el.setModeSimpleCard.classList.toggle("selected", !isPro);
    el.setModeProCard.classList.toggle("selected", isPro);
    el.setModeSimpleBadge.classList.toggle("hidden", isPro);
    el.setModeProBadge.classList.toggle("hidden", !isPro);

    for (const card of el.presetCards) {
      const p = card.getAttribute("data-preset");
      card.classList.toggle("selected", p === draftSettings.themePreset);
    }

    const pal = getActivePaletteForSettings(draftSettings);
    const pairs = [
      [el.palBgColor, el.palBgHex, pal.bg],
      [el.palSurfaceColor, el.palSurfaceHex, pal.surface],
      [el.palBorderColor, el.palBorderHex, pal.border],
      [el.palTextColor, el.palTextHex, pal.text],
      [el.palAccentColor, el.palAccentHex, pal.accent],
      [el.palOkColor, el.palOkHex, pal.ok],
    ];
    for (const [picker, hexInput, val] of pairs) {
      const upper = val.toUpperCase();
      picker.value = upper;
      if (document.activeElement !== hexInput) {
        hexInput.value = upper;
      }
    }

    el.customDotBg.style.background = draftSettings.customPalette.bg;
    el.customDotSf.style.background = draftSettings.customPalette.surface;
    el.customDotAc.style.background = draftSettings.customPalette.accent;

    const lp = el.palettePreviewBox.style;
    lp.setProperty("--lp-bg", pal.bg);
    lp.setProperty("--lp-surface", pal.surface);
    lp.setProperty("--lp-border", pal.border);
    lp.setProperty("--lp-text", pal.text);
    lp.setProperty("--lp-accent", pal.accent);
    lp.setProperty("--lp-ok", pal.ok);

    const ratio = contrastRatio(pal.text, pal.surface);
    const tier = ratio >= 7 ? "AAA" : ratio >= 4.5 ? "AA" : "Низкий";
    el.paletteContrastBadge.textContent = `Контраст текста ${ratio.toFixed(1)}:1 · ${tier}`;
    el.paletteContrastBadge.className =
      "badge " + (ratio >= 4.5 ? "badge-ok" : ratio >= 3 ? "badge-warn" : "badge-err");
    el.lpReadabilityBadge.textContent = ratio >= 4.5 ? "Читаемо" : "Слабый контраст";
    el.lpReadabilityBadge.className =
      "badge badge-xs " + (ratio >= 4.5 ? "badge-ok" : "badge-warn");

    el.chkMinimizeToTray.checked = Boolean(draftSettings.minimizeToTray);
    el.chkCheckUpdatesOnStart.checked = Boolean(draftSettings.checkUpdatesOnStart);
    if (el.chkExternalOverlayEnabled) {
      el.chkExternalOverlayEnabled.checked = draftSettings.externalOverlayEnabled !== false;
    }
    if (el.selOverlayHotkey) {
      el.selOverlayHotkey.value = draftSettings.overlayHotkey || "shift_tab_and_alt_l";
    }
    if (el.selOverlayToastCorner) {
      el.selOverlayToastCorner.value = draftSettings.overlayToastCorner || "bottom-right";
    }

    // Network overview
    if (bridgesStatus) {
      el.setNetBridgeDll.textContent = bridgesStatus.bridgeDllReady ? "Готов" : "Не найден";
      el.setNetSteam.textContent = bridgesStatus.steamBridgePresent ? "Готов" : "Не установлен";
      el.setNetEos.textContent = bridgesStatus.eosBridgePresent
        ? "Готов"
        : "Не установлен (ручной импорт)";
      if (el.setNetPhoton) {
        el.setNetPhoton.textContent = photonStatus?.running
          ? `Активен (UDP ${photonStatus.nameserverPort}/${photonStatus.masterPort}/${photonStatus.gamePort})`
          : "Встроен · готов (автозапуск)";
      }
      if (el.setNetBepInEx) {
        el.setNetBepInEx.textContent = bridgesStatus.bepinexLoaderPresent
          ? "Готов"
          : "Не установлен";
      }
    }
    el.setNetPorthole.textContent = portholeStatus?.available ? "Готов" : "Не найден";
    if (el.setNetIroh) {
      el.setNetIroh.textContent = formatTunnelKind(tunnelStatus);
    }
    if (el.tunnelRelayUrlsInput) {
      el.tunnelRelayUrlsInput.value = (uiSettings.tunnelRelayUrls || []).join(", ");
    }
  }

  function bindColorPair(picker, hexInput, key) {
    const updateValue = (raw) => {
      if (!draftSettings) return;
      const rgb = parseHexRgb(raw);
      if (!rgb) return;
      const norm = rgbToHex(rgb[0], rgb[1], rgb[2]);
      if (draftSettings.themePreset !== "custom") {
        draftSettings.customPalette = { ...getActivePaletteForSettings(draftSettings) };
        draftSettings.themePreset = "custom";
      }
      draftSettings.customPalette[key] = norm;
      renderSettingsModalControls();
    };
    picker.addEventListener("input", () => updateValue(picker.value));
    hexInput.addEventListener("input", () => updateValue(hexInput.value));
  }

  function openSettingsModal(initialTab = "appearance") {
    draftSettings = JSON.parse(JSON.stringify(uiSettings));
    el.paletteImportRow.classList.add("hidden");
    el.paletteImportInput.value = "";
    setSettingsTab(initialTab);
    invoke("get_photon_status")
      .then((st) => {
        photonStatus = st;
        if (!el.settingsModal.classList.contains("hidden")) {
          renderSettingsModalControls();
        }
      })
      .catch(() => {});
    renderSettingsModalControls();
    renderUpdateUi();
    el.settingsModal.classList.remove("hidden");
  }

  function closeSettingsModal() {
    el.settingsModal.classList.add("hidden");
    draftSettings = null;
  }

  function renderUpdateUi() {
    const cur = updateResult?.currentVersion || "1.0.0";
    if (el.settingsModalVersion) {
      el.settingsModalVersion.textContent = `v${cur}`;
    }
    if (updateResult?.updateAvailable && updateResult?.latestVersion) {
      el.updateBadgeDot.classList.remove("hidden");
      el.updateBadgePill.classList.remove("hidden");
      el.updateBadgePill.textContent = `v${updateResult.latestVersion}`;
      el.settingsUpdatePill.classList.remove("hidden");
      el.settingsUpdatePill.textContent = `v${updateResult.latestVersion}`;
      el.settingsUpdateStatusText.textContent = `Доступна новая версия v${updateResult.latestVersion} (сейчас v${cur})`;
      if (el.installUpdateNowBtn) {
        el.installUpdateNowBtn.classList.toggle("hidden", !updateResult.canAutoUpdate);
      }
      el.openReleasePageBtn.classList.toggle("hidden", !updateResult.releaseUrl);
    } else {
      el.updateBadgeDot.classList.add("hidden");
      el.updateBadgePill.classList.add("hidden");
      el.settingsUpdatePill.classList.add("hidden");
      if (el.installUpdateNowBtn) {
        el.installUpdateNowBtn.classList.add("hidden");
      }
      el.openReleasePageBtn.classList.add("hidden");
      if (updateResult?.error) {
        el.settingsUpdateStatusText.textContent = `Текущая версия v${cur} · не удалось проверить GitHub`;
      } else if (updateResult?.latestVersion) {
        el.settingsUpdateStatusText.textContent = `У вас актуальная версия v${cur}`;
      } else {
        el.settingsUpdateStatusText.textContent = `Текущая версия: v${cur}`;
      }
    }
  }

  async function runUpdateCheck(manual = false) {
    if (manual && el.checkUpdatesNowBtn) {
      el.checkUpdatesNowBtn.disabled = true;
      el.checkUpdatesNowBtn.textContent = "Проверка…";
    }
    try {
      updateResult = await invoke("check_github_update");
      renderUpdateUi();
    } catch {
    } finally {
      if (manual && el.checkUpdatesNowBtn) {
        el.checkUpdatesNowBtn.disabled = false;
        el.checkUpdatesNowBtn.textContent = "Проверить сейчас";
      }
    }
  }

  // --- Profile, Scanning, Launching ---

  async function applyProfile(nameOverride) {
    showError("");
    const bindIp = el.adapterSelect.value || "0.0.0.0";
    const broadcastAddrs = [];
    if (bindIp === "0.0.0.0") {
      for (const a of adapters) {
        if (a.isRecommended && a.broadcastIp) {
          broadcastAddrs.push(a.broadcastIp);
        }
      }
    } else {
      const selected = adapters.find((a) => a.ip === bindIp);
      if (selected && selected.broadcastIp) {
        broadcastAddrs.push(selected.broadcastIp);
      }
    }

    const nameVal = (nameOverride !== undefined ? nameOverride : el.playerNameInput.value).trim();
    try {
      state = await invoke("set_profile", {
        playerName: nameVal || "Игрок",
        bindIp,
        broadcastAddrs,
        localLoopbackDiscovery: el.loopbackCheck.checked,
      });
      appendLog(`Сетевой профиль обновлён (${bindIp})`);
      renderAll();
    } catch (err) {
      showError(String(err));
    }
  }

  async function handleAutoDiscoverStores() {
    showError("");
    showInfo("");
    try {
      const res = await invoke("auto_discover_store_games");
      state = res.state;
      showInfo(`Автопоиск завершён: добавлено игр — ${res.addedCount}`);
      appendLog(`Автопоиск из магазинов: +${res.addedCount} игр`);
      renderAll();
    } catch (err) {
      showError(String(err));
    }
  }

  async function handleRecursiveScan() {
    showError("");
    showInfo("");
    try {
      const folder = await invoke("pick_game_folder");
      if (!folder) return;
      const res = await invoke("scan_directory", { rootDir: folder, maxDepth: 3 });
      state = res.state;
      showInfo(`Сканирование завершено: добавлено игр — ${res.addedCount}`);
      appendLog(`Рекурсивный скан ${folder}: +${res.addedCount} игр`);
      renderAll();
    } catch (err) {
      showError(String(err));
    }
  }

  async function handleAddSingleGame() {
    showError("");
    showInfo("");
    try {
      const folder = await invoke("pick_game_folder");
      if (!folder) return;
      const game = await invoke("add_game", { gameDir: folder });
      state = await invoke("get_state");
      openGamePage(game.id);
      appendLog(`Добавлена игра: ${game.inspection.gameName}`);
    } catch (err) {
      showError(String(err));
    }
  }

  function parseHostPort(raw) {
    const trimmed = raw.trim();
    const parts = trimmed.split(":");
    if (parts.length !== 2) {
      throw new Error("Укажите адрес в формате IP:Port, например 192.168.0.15:47821");
    }
    const port = Number.parseInt(parts[1], 10);
    if (!Number.isInteger(port) || port < 1024 || port > 65535) {
      throw new Error("Порт должен быть числом от 1024 до 65535");
    }
    return { hostIp: parts[0].trim(), sessionPort: port };
  }

  async function launchSelectedGame(explicitMode, explicitLobbyId = null) {
    const game = getSelectedGame();
    if (!game || isLaunchingGame) return;
    isLaunchingGame = true;
    if (el.sgLaunchBtn) el.sgLaunchBtn.disabled = true;
    if (el.launchGameBtn) el.launchGameBtn.disabled = true;
    if (el.sgJoinHostLobbyBtn) el.sgJoinHostLobbyBtn.disabled = true;
    if (el.joinHostLobbyBtnPro) el.joinHostLobbyBtnPro.disabled = true;
    showError("");
    try {
      const sess = state?.session;
      const isJoinedThisGame = Boolean(
        sess && sess.status === "joined" && (!sess.gameId || sess.gameId === game.id)
      );
      const connectLobbyId =
        explicitLobbyId || (isJoinedThisGame && sess.gameLobbyId ? sess.gameLobbyId : null);

      const live = await refreshRunningGameStatus(game.id);
      if (live.running) {
        if (isJoinedThisGame) {
          if (!connectLobbyId) {
            showError(
              "Хост ещё не создал лобби внутри игры — подождите, пока хост создаст лобби, и нажмите «Присоединиться к хосту» снова."
            );
            return;
          }
          await invoke("join_running_game_lobby", {
            gameId: game.id,
            lobbyId: connectLobbyId,
          });
          appendLog(
            `Отправлена команда входа в лобби хоста (${connectLobbyId}) в запущенную игру "${game.inspection.gameName}"`
          );
          showInfo(
            `Запрос на вход в лобби хоста (${connectLobbyId}) отправлен — переключитесь на окно игры`
          );
          return;
        }
        showInfo(`Игра «${game.inspection.gameName}» уже запущена`);
        return;
      }

      const launchMode =
        explicitMode ||
        (el.launchModeSelect ? el.launchModeSelect.value : chooseGameCompatibility(game.inspection).mode);
      const gamePort = clampPort(el.gamePortInput?.value, 47584);
      const enableOverlay = el.steamOverlayCheck ? el.steamOverlayCheck.checked : true;
      const enableOfflineCloudPatch = el.offlineCloudPatchCheck
        ? el.offlineCloudPatchCheck.checked
        : true;
      const modProfile = getModProfileForGame(game.id);

      await invoke("launch_game", {
        gameId: game.id,
        launchMode,
        gamePort,
        enableOverlay,
        enableOfflineCloudPatch,
        modProfile,
        connectLobbyId,
      });
      const label =
        launchMode === "steam"
          ? "через Steam"
          : launchMode === "bridge"
            ? "с LAN-мостом"
            : "напрямую";
      const lobbyNote = connectLobbyId ? `, вход в лобби ${connectLobbyId}` : "";
      appendLog(`Запущена игра "${game.inspection.gameName}" (${label}, профиль ${modProfile}${lobbyNote})`);
      showInfo(`Запуск «${game.inspection.gameName}» (${label}${lobbyNote})`);
      setTimeout(() => {
        refreshRunningGameStatus(game.id);
      }, 1500);
    } catch (err) {
      showError(String(err));
    } finally {
      isLaunchingGame = false;
      if (el.sgLaunchBtn) el.sgLaunchBtn.disabled = false;
      if (el.launchGameBtn) el.launchGameBtn.disabled = false;
      if (el.sgJoinHostLobbyBtn) el.sgJoinHostLobbyBtn.disabled = false;
      if (el.joinHostLobbyBtnPro) el.joinHostLobbyBtnPro.disabled = false;
    }
  }

  async function rescanSelectedGame() {
    const game = getSelectedGame();
    if (!game) return;
    showError("");
    try {
      await invoke("add_game", { gameDir: game.inspection.gameDir });
      state = await invoke("get_state");
      appendLog(`Обновлена карточка игры: ${game.inspection.gameName}`);
      renderAll();
    } catch (err) {
      showError(String(err));
    }
  }

  async function removeSelectedGame() {
    const game = getSelectedGame();
    if (!game) return;
    showError("");
    try {
      state = await invoke("remove_game", { gameId: game.id });
      selectedGameId = null;
      setView("library");
      renderAll();
    } catch (err) {
      showError(String(err));
    }
  }

  async function switchUiModeImmediate(nextMode) {
    uiSettings.uiMode = nextMode;
    applyUiModeClass(nextMode);
    try {
      uiSettings = await invoke("save_ui_settings", { newSettings: uiSettings });
      applySettingsToUi();
    } catch (err) {
      showError(String(err));
    }
  }

  async function importModForSelectedGame() {
    const game = getSelectedGame();
    if (!game) return;
    showError("");
    try {
      const filePath = await invoke("pick_mod_file");
      if (!filePath) return;
      await invoke("import_mod", { gameId: game.id, filePath });
      state = await invoke("get_state");
      showInfo("Мод добавлен в изолированную библиотеку LocalMulti");
      renderAll();
    } catch (err) {
      showError(String(err));
    }
  }

  async function syncModsNow() {
    if (isSyncingMods) return;
    isSyncingMods = true;
    if (el.sgSyncModsBtn) el.sgSyncModsBtn.disabled = true;
    if (el.syncModsBtn) el.syncModsBtn.disabled = true;
    showError("");
    showInfo("");
    try {
      const res = await invoke("sync_mods_from_host");
      state = res.state;
      showInfo(`Синхронизировано модов: ${res.syncedFiles.join(", ")}`);
      appendLog(`Синхронизация с хостом: ${res.syncedFiles.join(", ")}`);
      renderAll();
    } catch (err) {
      showError(String(err));
    } finally {
      isSyncingMods = false;
      if (el.sgSyncModsBtn) el.sgSyncModsBtn.disabled = false;
      if (el.syncModsBtn) el.syncModsBtn.disabled = false;
    }
  }

  // --- Room Mini-Chat & Achievements Modal (v0.6.5) ---

  function renderRoomChat(session) {
    if (!el.sgChatList) return;
    const msgs = session?.chatMessages || [];
    while (el.sgChatList.firstChild) {
      el.sgChatList.removeChild(el.sgChatList.firstChild);
    }
    if (msgs.length === 0) {
      const empty = document.createElement("div");
      empty.className = "muted";
      empty.textContent = "Пока нет сообщений — напишите другу прямо здесь.";
      el.sgChatList.appendChild(empty);
      return;
    }
    for (const m of msgs) {
      const row = document.createElement("div");
      row.className = "room-chat-msg"
        + (m.kind === "config" ? " room-chat-msg-config" : "")
        + (m.kind === "invite" ? " room-chat-msg-invite" : "");
      const meta = document.createElement("div");
      meta.className = "room-chat-meta";
      const sender = document.createElement("span");
      sender.className = "room-chat-sender";
      const suffix = m.kind === "config" ? " · конфиг" : (m.kind === "invite" ? " · приглашение" : "");
      sender.textContent = m.senderName + suffix;
      const time = document.createElement("span");
      time.className = "mono";
      time.textContent = m.timestampDisplay || "";
      meta.appendChild(sender);
      meta.appendChild(time);
      const text = document.createElement("div");
      text.className = "room-chat-text";
      text.textContent = m.text;
      row.appendChild(meta);
      row.appendChild(text);
      el.sgChatList.appendChild(row);
    }
    el.sgChatList.scrollTop = el.sgChatList.scrollHeight;
  }

  let lastAchBadgeGameId = "";
  async function refreshAchievementsBadge(game, force = false) {
    if (!el.sgAchievementsBadge || !game) return;
    if (!force && lastAchBadgeGameId === game.id) return;
    lastAchBadgeGameId = game.id;
    try {
      const snap = await invoke("get_game_achievements", { gameId: game.id });
      if (selectedGameId === game.id) {
        el.sgAchievementsBadge.textContent = `${snap.unlockedCount}/${snap.totalCount}`;
      }
    } catch {}
  }

  async function openAchievementsModal(game) {
    if (!el.achievementsModal || !game) return;
    el.achModalTitle.textContent = `Достижения · ${game.inspection.gameName}`;
    el.achModalCountBadge.textContent = "…";
    el.achModalProgressFill.style.width = "0%";
    while (el.achModalList.firstChild) {
      el.achModalList.removeChild(el.achModalList.firstChild);
    }
    el.achievementsModal.classList.remove("hidden");
    try {
      const snap = await invoke("get_game_achievements", { gameId: game.id });
      el.achModalCountBadge.textContent = `${snap.unlockedCount} / ${snap.totalCount}`;
      if (el.sgAchievementsBadge) {
        el.sgAchievementsBadge.textContent = `${snap.unlockedCount}/${snap.totalCount}`;
      }
      const pct = snap.totalCount > 0 ? Math.round((snap.unlockedCount / snap.totalCount) * 100) : 0;
      el.achModalProgressFill.style.width = `${pct}%`;
      if (!snap.items || snap.items.length === 0) {
        const empty = document.createElement("div");
        empty.className = "muted";
        empty.textContent = "Локальная схема достижений и файл achievements.json пока не найдены.";
        el.achModalList.appendChild(empty);
        return;
      }
      for (const item of snap.items) {
        const row = document.createElement("div");
        row.className = "ach-row" + (item.unlocked ? " unlocked" : "");
        const icon = document.createElement("div");
        icon.className = "ach-icon";
        if (item.iconDataUrl) {
          const img = document.createElement("img");
          img.src = item.iconDataUrl;
          img.alt = "";
          icon.appendChild(img);
        } else {
          icon.textContent = item.unlocked ? "★" : "○";
        }
        const info = document.createElement("div");
        info.className = "ach-info";
        const title = document.createElement("div");
        title.className = "ach-title";
        title.textContent = item.displayName;
        const desc = document.createElement("div");
        desc.className = "ach-desc";
        desc.textContent =
          item.hidden && !item.unlocked
            ? "Скрытое достижение"
            : item.description || item.apiName;
        info.appendChild(title);
        info.appendChild(desc);
        const badge = document.createElement("span");
        badge.className = "badge mono " + (item.unlocked ? "badge-ok" : "badge-muted");
        badge.textContent = item.unlocked ? "Открыто" : "Закрыто";
        row.appendChild(icon);
        row.appendChild(info);
        row.appendChild(badge);
        el.achModalList.appendChild(row);
      }
    } catch (err) {
      showError(String(err));
    }
  }

  // --- Antivirus exclusions (explicit button only) ---

  let avExclusionPaths = [];
  let isAddingAvExclusions = false;

  function setAvStatus(text, ok) {
    if (!el.avStatusText) return;
    el.avStatusText.textContent = text || "";
    el.avStatusText.classList.toggle("hidden", !text);
    el.avStatusText.classList.toggle("av-status-ok", Boolean(text) && ok === true);
    el.avStatusText.classList.toggle("av-status-err", Boolean(text) && ok === false);
  }

  function renderAvPaths() {
    if (!el.avPathsList) return;
    while (el.avPathsList.firstChild) {
      el.avPathsList.removeChild(el.avPathsList.firstChild);
    }
    const labels = ["Папка LocalMulti.exe", "Данные (%LOCALAPPDATA%)"];
    avExclusionPaths.forEach((p, idx) => {
      const row = document.createElement("div");
      row.className = "kv-row";
      const k = document.createElement("span");
      k.className = "muted";
      k.textContent = labels[idx] || "Папка";
      const v = document.createElement("span");
      v.className = "mono";
      v.textContent = p;
      row.appendChild(k);
      row.appendChild(v);
      el.avPathsList.appendChild(row);
    });
  }

  async function refreshAvPaths() {
    try {
      avExclusionPaths = await invoke("get_av_exclusion_paths");
      if (el.avAddExclusionsBtn) el.avAddExclusionsBtn.disabled = false;
    } catch (err) {
      avExclusionPaths = [];
      if (el.avAddExclusionsBtn) el.avAddExclusionsBtn.disabled = true;
      setAvStatus(String(err), false);
    }
    renderAvPaths();
  }

  async function addAvExclusionsNow() {
    if (isAddingAvExclusions || !el.avAddExclusionsBtn || el.avAddExclusionsBtn.disabled) return;
    isAddingAvExclusions = true;
    el.avAddExclusionsBtn.disabled = true;
    setAvStatus("Подтвердите запрос прав администратора (UAC)…", null);
    try {
      const res = await invoke("add_av_exclusions");
      setAvStatus(res.message, true);
      appendLog("Папки LocalMulti добавлены в исключения Защитника Windows");
    } catch (err) {
      setAvStatus(String(err), false);
    } finally {
      isAddingAvExclusions = false;
      el.avAddExclusionsBtn.disabled = false;
    }
  }

  let isInstallingUpdate = false;
  let isCheckingFirewall = false;
  let isAddingFirewallRules = false;

  function setUpdateProgress(msg, ok) {
    if (!el.updateProgressText) return;
    el.updateProgressText.textContent = msg || "";
    el.updateProgressText.classList.toggle("hidden", !msg);
    el.updateProgressText.classList.toggle("av-status-ok", Boolean(msg) && ok === true);
    el.updateProgressText.classList.toggle("av-status-err", Boolean(msg) && ok === false);
  }

  async function installUpdateNow() {
    if (
      isInstallingUpdate ||
      !updateResult?.canAutoUpdate ||
      !updateResult.setupDownloadUrl ||
      !updateResult.setupAssetName ||
      !updateResult.checksumsDownloadUrl
    ) {
      return;
    }
    isInstallingUpdate = true;
    if (el.installUpdateNowBtn) el.installUpdateNowBtn.disabled = true;
    if (el.checkUpdatesNowBtn) el.checkUpdatesNowBtn.disabled = true;
    setUpdateProgress("Подготовка к загрузке обновления…", null);
    try {
      const msg = await invoke("install_github_update", {
        setupUrl: updateResult.setupDownloadUrl,
        setupName: updateResult.setupAssetName,
        checksumsUrl: updateResult.checksumsDownloadUrl,
      });
      setUpdateProgress(msg, true);
      appendLog(msg);
    } catch (err) {
      setUpdateProgress(String(err), false);
    } finally {
      isInstallingUpdate = false;
      if (el.installUpdateNowBtn) el.installUpdateNowBtn.disabled = false;
      if (el.checkUpdatesNowBtn) el.checkUpdatesNowBtn.disabled = false;
    }
  }

  function setFwStatus(msg, ok) {
    if (!el.fwStatusText) return;
    el.fwStatusText.textContent = msg || "";
    el.fwStatusText.classList.toggle("hidden", !msg);
    el.fwStatusText.classList.toggle("av-status-ok", Boolean(msg) && ok === true);
    el.fwStatusText.classList.toggle("av-status-err", Boolean(msg) && ok === false);
  }

  function renderFirewallRules(report) {
    if (!el.fwRulesList) return;
    while (el.fwRulesList.firstChild) {
      el.fwRulesList.removeChild(el.fwRulesList.firstChild);
    }
    const rules = report?.rules || [];
    for (const r of rules) {
      const row = document.createElement("div");
      row.className = "kv-row";
      const k = document.createElement("span");
      k.className = "muted";
      k.textContent = r.displayName;
      const v = document.createElement("span");
      v.className = "mono";
      v.textContent = r.allowed ? "Разрешено" : "Нет правила";
      row.appendChild(k);
      row.appendChild(v);
      el.fwRulesList.appendChild(row);
    }
    if (report?.summary) {
      setFwStatus(report.summary, report.allAllowed === true);
    }
  }

  async function refreshFirewallStatus() {
    if (isCheckingFirewall) return;
    isCheckingFirewall = true;
    try {
      const report = await invoke("check_firewall_status", {
        gameId: selectedGameId || null,
      });
      renderFirewallRules(report);
    } catch (err) {
      setFwStatus(String(err), false);
    } finally {
      isCheckingFirewall = false;
    }
  }

  async function addFirewallRulesNow() {
    if (isAddingFirewallRules || !el.fwAddRulesBtn) return;
    isAddingFirewallRules = true;
    el.fwAddRulesBtn.disabled = true;
    setFwStatus("Подтвердите запрос прав администратора (UAC)…", null);
    try {
      const res = await invoke("add_firewall_rules", {
        gameId: selectedGameId || null,
      });
      setFwStatus(res.message, true);
      appendLog(res.message);
      await refreshFirewallStatus();
    } catch (err) {
      setFwStatus(String(err), false);
    } finally {
      isAddingFirewallRules = false;
      el.fwAddRulesBtn.disabled = false;
    }
  }

  async function exportReportBundle(opts = {}) {
    try {
      const zipPath = await invoke("export_crash_report_bundle", {
        gameId: opts.gameId || selectedGameId || null,
        exitCode: opts.exitCode ?? null,
        elapsedSecs: opts.elapsedSecs ?? null,
        summary: opts.summary || null,
      });
      showInfo(`Отчёт собран и открыт в Проводнике: ${zipPath}`);
      appendLog(`Диагностический архив создан: ${zipPath}`);
    } catch (err) {
      showError(String(err));
    }
  }

  async function leaveOrCloseActiveRoom() {
    if (isLeavingRoom) return;
    isLeavingRoom = true;
    if (el.sgLeaveCloseBtn) el.sgLeaveCloseBtn.disabled = true;
    if (el.leaveOrCloseBtn) el.leaveOrCloseBtn.disabled = true;
    showError("");
    try {
      if (state?.session?.status === "hosting") {
        state = await invoke("close_room");
      } else {
        state = await invoke("leave_room");
      }
      prevSessionStatus = state?.session?.status || "idle";
      portholeStatus = await invoke("get_porthole_status");
      tunnelStatus = await invoke("get_tunnel_status");
      renderAll();
    } catch (err) {
      showError(String(err));
    } finally {
      isLeavingRoom = false;
      if (el.sgLeaveCloseBtn) el.sgLeaveCloseBtn.disabled = false;
      if (el.leaveOrCloseBtn) el.leaveOrCloseBtn.disabled = false;
    }
  }

  function runV070Preview(mode) {
    uiSettings = {
      ...uiSettings,
      uiMode: "simple",
      themePreset: "1A_electric_cobalt",
      hostTransport: "iroh",
      asyncCoopRelay: true,
      autoBackupOnExit: true,
      customCovers: {},
      lastSession: {
        gameId: "g1",
        gameName: "Echo Mates",
        roomName: "Кооп-вечер",
        inviteCode: "LM-DEMO-V070-CODE",
        role: "hosting",
      },
    };
    state = {
      playerName: "Игрок 1",
      bindIp: "127.0.0.1",
      broadcastAddrs: [],
      localLoopbackDiscovery: true,
      discoveryPort: 47820,
      discoveredRooms: [],
      games: [
        {
          id: "g1",
          inspection: {
            gameName: "Echo Mates",
            gameDir: "Games/EchoMates",
            executablePath: "Games/EchoMates/EchoMates.exe",
            engine: "Unity (IL2CPP)",
            steamAppId: "3123450",
            networkingStack: ["Steamworks"],
            recommendedMode: "LAN-мост",
            modManifest: { loader: "bepinex", mods: [{ name: "CoopFix.dll", relativePath: "LocalMulti/CoopFix.dll", sha256: "abc123", sizeBytes: 120000, source: "localmulti" }], manifestHash: "abc" },
            artwork: {},
            hasAntiCheat: false,
            usesDx12Agility: true,
          },
        },
        {
          id: "g2",
          inspection: {
            gameName: "Carrot Planet",
            gameDir: "Games/CarrotPlanet",
            executablePath: "Games/CarrotPlanet/CarrotPlanet.exe",
            engine: "Unity (Mono)",
            steamAppId: "4963520",
            networkingStack: ["Steamworks"],
            recommendedMode: "LAN-мост",
            modManifest: { loader: "none", mods: [], manifestHash: "" },
            artwork: {},
            hasAntiCheat: false,
            usesDx12Agility: false,
          },
        },
      ],
      session: mode === "v070_game"
        ? {
            status: "hosting",
            roomId: "r1",
            roomName: "Кооп-вечер",
            gameId: "g1",
            gameName: "Echo Mates",
            hostAddr: "127.0.0.1:47821",
            sessionPort: 47821,
            maxPlayers: 4,
            gameLobbyId: "109775240967234373",
            peers: [
              {
                peerId: "p1",
                playerName: "Игрок 1",
                addr: "127.0.0.1:47821",
                isHost: true,
                pingMs: 0,
                preflight: { exeSizeBytes: 2048000, exeFingerprint: "a1b2c3d4e5f60718", bridgeReady: true, ready: true, autoJoinLobby: false },
              },
              {
                peerId: "p2",
                playerName: "Друг",
                addr: "P2P (iroh)",
                isHost: false,
                pingMs: 24,
                modDiff: { isCompatible: true, missingOnClient: [], extraOnClient: [], versionMismatch: [] },
                preflight: { exeSizeBytes: 2048000, exeFingerprint: "a1b2c3d4e5f60718", bridgeReady: true, ready: true, autoJoinLobby: true },
              },
            ],
            chatMessages: [
              { id: 1, senderName: "Игрок 1", text: "Создал комнату, все готовы?", timestampDisplay: "15:10", kind: "chat" },
              { id: 2, senderName: "Друг", text: "Готов! Авто-вход включён.", timestampDisplay: "15:11", kind: "chat" },
            ],
          }
        : { status: "idle", maxPlayers: 4, peers: [], chatMessages: [] },
    };
    playHistory = {
      gameStats: {
        g1: { totalSeconds: 15120, sessionsCount: 5, lastPlayedEpochSecs: 1797678000 },
        g2: { totalSeconds: 4500, sessionsCount: 2, lastPlayedEpochSecs: 1797650000 },
      },
      sessions: [
        {
          id: "s1",
          gameId: "g1",
          gameName: "Echo Mates",
          roomName: "Кооп-вечер",
          role: "hosting",
          transport: "iroh",
          inviteCode: "LM-DEMO-V070-CODE",
          startedEpochSecs: 1797675000,
          durationSecs: 5040,
          peers: ["Друг"],
          saveSlotName: "С друзьями",
        },
        {
          id: "s2",
          gameId: "g2",
          gameName: "Carrot Planet",
          roomName: "Пятничный забег",
          role: "joined",
          transport: "iroh",
          inviteCode: "LM-DEMO-CP",
          startedEpochSecs: 1797645000,
          durationSecs: 2700,
          peers: ["Напарник"],
          saveSlotName: "Основной мир",
        },
      ],
      friends: [
        { name: "Друг", lastGameName: "Echo Mates", lastSeenEpochSecs: 1797678000, sessionsTogether: 5 },
        { name: "Напарник", lastGameName: "Carrot Planet", lastSeenEpochSecs: 1797650000, sessionsTogether: 2 },
      ],
    };
    currentSaveSlots = {
      activeSlotId: "slot_1",
      slots: [
        { id: "default", name: "Основной мир", updatedAtDisplay: "14:20 UTC", sizeBytes: 12400, fileCount: 2 },
        { id: "slot_1", name: "С друзьями", updatedAtDisplay: "15:05 UTC", sizeBytes: 28600, fileCount: 3 },
      ],
    };
    currentSaveStatus = {
      detectedSaveDir: "Saves/EchoMates",
      snapshotsRoot: "saves/g1",
      snapshots: [{ id: "snap1", createdAtDisplay: "15:05 UTC", sizeBytes: 28600, fileCount: 3, note: "После выхода · С друзьями" }],
    };
    currentInviteCode = "LM-DEMO-V070-CODE";
    localPeerReady = true;
    applySettingsToUi();
    setDaemonStatus(true, "Сервис активен");
    if (mode === "v070_game") {
      selectedGameId = "g1";
      setView("game");
      renderAll();
    } else if (mode === "v070_history") {
      setView("library");
      renderAll();
      renderRepeatBar();
      el.historyModal.classList.remove("hidden");
      renderHistoryModal();
    } else {
      setView("library");
      renderAll();
      renderRepeatBar();
    }
  }

  async function init() {
    const previewMode = new URLSearchParams(window.location.search).get("preview");
    if (previewMode && previewMode.startsWith("v070_")) {
      runV070Preview(previewMode);
      return;
    }
    // Mode toggle in top bar
    el.modeSimpleBtn.addEventListener("click", () => switchUiModeImmediate("simple"));
    el.modeProBtn.addEventListener("click", () => switchUiModeImmediate("pro"));

    el.backToLibBtn.addEventListener("click", () => {
      setView("library");
      renderAll();
    });

    // Quick-join from library & Simple Mode
    el.quickInviteJoinBtn.addEventListener("click", () =>
      joinByUniversalCode(el.quickInviteInput.value, null)
    );
    el.sgJoinCodeBtn.addEventListener("click", () =>
      joinByUniversalCode(el.sgJoinCodeInput.value, selectedGameId)
    );
    el.sgQuickJoinCodeBtn.addEventListener("click", () =>
      joinByUniversalCode(el.sgQuickJoinCodeInput.value, selectedGameId)
    );
    el.sgReconnectBtn.addEventListener("click", () => {
      if (uiSettings.lastSession?.inviteCode) {
        joinByUniversalCode(uiSettings.lastSession.inviteCode, uiSettings.lastSession.gameId);
      }
    });

    // Simple Mode Sidebar & Host actions
    el.sgLaunchBtn.addEventListener("click", () => {
      const game = getSelectedGame();
      if (!game) return;
      const mode = gameHasSteamLaunchChoice(game.inspection)
        ? getSimpleSteamLaunchMode(game)
        : chooseGameCompatibility(game.inspection).mode;
      launchSelectedGame(mode);
    });
    el.sgMoreBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      el.sgMoreMenu.classList.toggle("hidden");
    });
    document.addEventListener("click", (e) => {
      if (el.sgMoreMenu && !e.target.closest(".more-menu-wrap")) {
        el.sgMoreMenu.classList.add("hidden");
      }
    });
    el.sgRescanBtn.addEventListener("click", () => {
      el.sgMoreMenu.classList.add("hidden");
      rescanSelectedGame();
    });
    el.sgOpenFolderBtn.addEventListener("click", async () => {
      el.sgMoreMenu.classList.add("hidden");
      const game = getSelectedGame();
      if (!game) return;
      try {
        await invoke("open_folder_in_explorer", { path: game.inspection.gameDir });
      } catch (err) {
        showError(String(err));
      }
    });
    el.sgRemoveBtn.addEventListener("click", () => {
      el.sgMoreMenu.classList.add("hidden");
      removeSelectedGame();
    });

    const setGameModProfile = async (profile) => {
      const game = getSelectedGame();
      if (!game) return;
      uiSettings.modProfiles = uiSettings.modProfiles || {};
      uiSettings.modProfiles[game.id] = profile;
      renderAll();
      try {
        uiSettings = await invoke("save_ui_settings", { newSettings: uiSettings });
      } catch {}
    };
    if (el.sgSteamOnlineBtn) {
      el.sgSteamOnlineBtn.addEventListener("click", () => setSimpleSteamLaunchMode("steam"));
    }
    if (el.sgSteamLanBtn) {
      el.sgSteamLanBtn.addEventListener("click", () => setSimpleSteamLaunchMode("bridge"));
    }
    el.sgProfileVanillaBtn.addEventListener("click", () => setGameModProfile("vanilla"));
    el.sgProfileCoopBtn.addEventListener("click", () => setGameModProfile("coop"));
    el.sgAddModBtn.addEventListener("click", importModForSelectedGame);

    el.sgPickSaveBtn.addEventListener("click", async () => {
      const game = getSelectedGame();
      if (!game) return;
      showError("");
      try {
        const res = await invoke("pick_save_folder", { gameId: game.id });
        if (res) {
          currentSaveStatus = res;
          uiSettings = await invoke("get_ui_settings");
          renderSimpleSaveBlock();
          showInfo("Папка сохранений привязана");
        }
      } catch (err) {
        showError(String(err));
      }
    });

    el.sgSaveBtn.addEventListener("click", async () => {
      const game = getSelectedGame();
      if (!game || el.sgSaveBtn.disabled) return;
      el.sgSaveBtn.disabled = true;
      showError("");
      showInfo("");
      try {
        if (!currentSaveStatus?.detectedSaveDir) {
          const picked = await invoke("pick_save_folder", { gameId: game.id });
          if (!picked) return;
          currentSaveStatus = picked;
          uiSettings = await invoke("get_ui_settings");
        }
        currentSaveStatus = await invoke("create_save_snapshot", {
          gameId: game.id,
          note: "Ручное сохранение",
        });
        renderSimpleSaveBlock();
        showInfo("Сохранение мира создано в %LOCALAPPDATA%\\LocalMulti\\saves");
      } catch (err) {
        showError(String(err));
      } finally {
        el.sgSaveBtn.disabled = false;
      }
    });

    el.sgRestoreBtn.addEventListener("click", async () => {
      const game = getSelectedGame();
      const latest = currentSaveStatus?.snapshots?.[0];
      if (!game || !latest) return;
      showError("");
      showInfo("");
      try {
        const count = await invoke("restore_save_snapshot", {
          gameId: game.id,
          snapshotId: latest.id,
        });
        currentSaveStatus = await invoke("get_save_status", { gameId: game.id });
        renderSimpleSaveBlock();
        showInfo(`Восстановлено файлов сохранения: ${count} (старый мир сохранён в резерв)`);
      } catch (err) {
        showError(String(err));
      }
    });

    const shareWorldSaveNow = async (btn) => {
      const game = getSelectedGame();
      if (!game) return;
      showError("");
      showInfo("");
      const origLabel = btn ? btn.textContent : "";
      if (btn) {
        btn.disabled = true;
        btn.textContent = "Отправка…";
      }
      try {
        const res = await invoke("share_world_save", { gameId: game.id });
        if (res?.mode === "p2p") {
          if (res.state) {
            state = res.state;
            renderAll();
          }
          await refreshSaveStatus(game.id);
          const msg = `Мир отправлен участникам комнаты по P2P (${formatBytes(res.bundleSize || 0)})`;
          showInfo(msg);
          appendLog(msg);
        } else {
          await refreshSaveStatus(game.id);
          showInfo("Открыта папка сохранённых бэкапов — отправьте последнюю папку/файлы другу");
        }
      } catch (err) {
        showError(String(err));
      } finally {
        if (btn) {
          btn.disabled = false;
          btn.textContent = origLabel;
        }
      }
    };

    const acceptWorldSaveNow = async (btn) => {
      const game = getSelectedGame();
      if (!game) return;
      showError("");
      showInfo("");
      const origLabel = btn ? btn.textContent : "";
      if (btn) {
        btn.disabled = true;
        btn.textContent = "Загрузка…";
      }
      try {
        const count = await invoke("accept_shared_save", { gameId: game.id });
        await refreshSaveStatus(game.id);
        const msg = `Мир принят (файлов: ${count}; старое сохранение оставлено в резерве)`;
        showInfo(msg);
        appendLog(msg);
      } catch (err) {
        showError(String(err));
      } finally {
        if (btn) {
          btn.disabled = false;
          btn.textContent = origLabel;
        }
      }
    };

    el.sgShareSaveBtn.addEventListener("click", () => shareWorldSaveNow(el.sgShareSaveBtn));
    if (el.shareSaveBtnPro) {
      el.shareSaveBtnPro.addEventListener("click", () => shareWorldSaveNow(el.shareSaveBtnPro));
    }
    if (el.sgAcceptSaveBtn) {
      el.sgAcceptSaveBtn.addEventListener("click", () => acceptWorldSaveNow(el.sgAcceptSaveBtn));
    }
    if (el.acceptSaveBtnPro) {
      el.acceptSaveBtnPro.addEventListener("click", () => acceptWorldSaveNow(el.acceptSaveBtnPro));
    }

    const acceptSharedSteamBridgeNow = async (btn) => {
      const missingBridge = pickMissingSharedBridge(state?.session);
      const cmdName = missingBridge ? missingBridge.cmd : "accept_shared_steam_bridge";
      const label = missingBridge ? missingBridge.label : "Steam LAN-мост";
      showError("");
      showInfo("");
      const origLabel = btn ? btn.textContent : "";
      if (btn) {
        btn.disabled = true;
        btn.textContent = "Загрузка…";
      }
      try {
        bridgesStatus = await invoke(cmdName);
        lastLaunchModeGameId = null;
        renderAll();
        const msg = `${label} скачан у хоста и установлен!`;
        showInfo(msg);
        appendLog(msg);
      } catch (err) {
        showError(String(err));
      } finally {
        if (btn) {
          btn.disabled = false;
          btn.textContent = origLabel;
        }
      }
    };

    if (el.sgAcceptBridgeBtn) {
      el.sgAcceptBridgeBtn.addEventListener("click", () =>
        acceptSharedSteamBridgeNow(el.sgAcceptBridgeBtn)
      );
    }
    if (el.acceptBridgeBtnPro) {
      el.acceptBridgeBtnPro.addEventListener("click", () =>
        acceptSharedSteamBridgeNow(el.acceptBridgeBtnPro)
      );
    }
    if (el.sgJoinHostLobbyBtn) {
      el.sgJoinHostLobbyBtn.addEventListener("click", () => {
        const game = getSelectedGame();
        const hasSteam = game?.inspection?.networkingStack?.some((s) =>
          s.toLowerCase().startsWith("steamworks")
        );
        const explicitMode = game
          ? hasSteam && !game.inspection.hasAntiCheat
            ? getSimpleSteamLaunchMode(game)
            : chooseGameCompatibility(game.inspection).mode
          : null;
        launchSelectedGame(explicitMode, state?.session?.gameLobbyId || null);
      });
    }
    if (el.joinHostLobbyBtnPro) {
      el.joinHostLobbyBtnPro.addEventListener("click", () =>
        launchSelectedGame(null, state?.session?.gameLobbyId || null)
      );
    }

    async function hostRoomWithOverlay({
      button,
      idleLabel,
      roomName,
      maxPlayers,
      sessionPort,
      gamePort,
      logCreated,
      directLog,
    }) {
      const game = getSelectedGame();
      if (!game || !button || button.disabled || isBusyOverlayVisible) return;
      showError("");
      showInfo("");
      button.disabled = true;
      button.textContent = "Создание…";
      showBusyOverlay("Создание комнаты…", "Запуск локальной сессии…");
      try {
        state = await invoke("host_room", {
          gameId: game.id,
          roomName,
          maxPlayers,
          sessionPort,
        });
        if (logCreated) {
          appendLog("Комната создана");
        }
        lastInvitePayloadKey = "";
        currentInviteCode = "";
        if (wantsIrohTransport()) {
          try {
            updateBusyOverlay("Открытие встроенного P2P-туннеля iroh… Подождите пару секунд");
            await ensurePortholeExposedForHost(sessionPort, gamePort);
            appendLog("Встроенный P2P-туннель iroh открыт");
          } catch (err) {
            showError("Комната создана, но P2P-туннель iroh не открылся: " + err);
          }
        } else if (wantsPortholeTransport()) {
          try {
            updateBusyOverlay("Открытие туннеля Porthole… Подождите несколько секунд");
            await ensurePortholeExposedForHost(sessionPort, gamePort);
            appendLog("Туннель Porthole открыт: код " + (portholeStatus.shareCode || "?"));
          } catch (err) {
            showError("Комната создана, но туннель Porthole не открылся: " + err);
          }
        } else {
          try {
            portholeStatus = await invoke("get_porthole_status");
          } catch {}
          try {
            tunnelStatus = await invoke("get_tunnel_status");
          } catch {}
          appendLog(directLog);
        }
        updateBusyOverlay("Подготовка кода приглашения LM-…");
        await refreshCurrentInviteCode(game);
        renderAll();
      } catch (err) {
        showError(String(err));
      } finally {
        hideBusyOverlay();
        button.disabled = false;
        button.textContent = idleLabel;
      }
    }

    el.sgHostBtn.addEventListener("click", () => {
      const roomName = el.sgRoomNameInput.value.trim() || "Локальная комната";
      const sessionPort = clampPort(el.sessionPortInput?.value, 47821);
      const gamePort = clampPort(el.gamePortInput?.value, 47584);
      hostRoomWithOverlay({
        button: el.sgHostBtn,
        idleLabel: "Создать комнату и код",
        roomName,
        maxPlayers: 8,
        sessionPort,
        gamePort,
        logCreated: false,
        directLog: "Комната создана для прямого подключения (без Porthole)",
      });
    });

    el.sgRefreshLanBtn.addEventListener("click", async () => {
      try {
        state = await invoke("refresh_discovery");
        renderAll();
      } catch (err) {
        showError(String(err));
      }
    });

    if (el.sgCopyLinkBtn) {
      el.sgCopyLinkBtn.addEventListener("click", async () => {
        await copyInviteNow(
          "Кликабельная ссылка скопирована — друг нажмёт в Discord/Telegram и войдёт в лобби",
          true
        );
      });
    }
    el.sgCopyInviteBtn.addEventListener("click", async () => {
      await copyInviteNow("Код приглашения LM-… скопирован — отправьте его другу", false);
    });
    el.sgLeaveCloseBtn.addEventListener("click", leaveOrCloseActiveRoom);
    el.sgSyncModsBtn.addEventListener("click", syncModsNow);

    // Pro Tabs & Library
    el.tabBtnLobby.addEventListener("click", () => setTab("lobby"));
    el.tabBtnMods.addEventListener("click", () => setTab("mods"));
    el.tabBtnDiag.addEventListener("click", () => setTab("diag"));

    el.librarySearchInput.addEventListener("input", renderLibraryGrid);
    if (el.autoDiscoverBtn) el.autoDiscoverBtn.addEventListener("click", handleAutoDiscoverStores);
    if (el.emptyAutoDiscoverBtn) {
      el.emptyAutoDiscoverBtn.addEventListener("click", handleAutoDiscoverStores);
    }
    el.libraryScanBtn.addEventListener("click", handleRecursiveScan);
    el.emptyScanBtn.addEventListener("click", handleRecursiveScan);
    el.addSingleGameBtn.addEventListener("click", handleAddSingleGame);

    el.playerNameInput.addEventListener("change", () => applyProfile(el.playerNameInput.value));
    el.simplePlayerNameInput.addEventListener("change", () =>
      applyProfile(el.simplePlayerNameInput.value)
    );
    el.adapterSelect.addEventListener("change", () => applyProfile());
    el.loopbackCheck.addEventListener("change", () => applyProfile());

    el.spawnSecondBtn.addEventListener("click", async () => {
      try {
        await invoke("spawn_second_instance");
        appendLog("Запущено второе тестовое окно LocalMulti (#2)");
      } catch (err) {
        showError(String(err));
      }
    });

    el.launchGameBtn.addEventListener("click", () => launchSelectedGame(null));
    if (el.launchModeSelect) {
      el.launchModeSelect.addEventListener("change", () => {
        const g = getSelectedGame();
        if (g) {
          simpleSteamLaunchChoices.set(g.id, el.launchModeSelect.value);
        }
      });
    }
    el.rescanGameBtn.addEventListener("click", rescanSelectedGame);
    el.removeGameBtn.addEventListener("click", removeSelectedGame);

    el.hostRoomBtn.addEventListener("click", () => {
      const maxPlayers = clampInt(el.maxPlayersInput.value, 2, 16, 4);
      const sessionPort = clampPort(el.sessionPortInput.value, 47821);
      const gamePort = clampPort(el.gamePortInput?.value, 47584);
      el.maxPlayersInput.value = String(maxPlayers);
      el.sessionPortInput.value = String(sessionPort);
      const roomName = el.roomNameInput.value.trim() || "Локальная комната";
      hostRoomWithOverlay({
        button: el.hostRoomBtn,
        idleLabel: "Создать комнату",
        roomName,
        maxPlayers,
        sessionPort,
        gamePort,
        logCreated: true,
        directLog: "Прямой режим: Porthole не открываем",
      });
    });

    el.refreshRoomsBtn.addEventListener("click", async () => {
      try {
        state = await invoke("refresh_discovery");
        renderAll();
      } catch (err) {
        showError(String(err));
      }
    });

    el.directJoinBtn.addEventListener("click", async () => {
      const game = getSelectedGame();
      if (!game || el.directJoinBtn.disabled || isBusyOverlayVisible) return;
      el.directJoinBtn.disabled = true;
      showError("");
      showBusyOverlay("Подключение к комнате…", "Соединение по прямому адресу…");
      try {
        await stopPortholeBestEffort();
        const { hostIp, sessionPort } = parseHostPort(el.directIpInput.value);
        state = await invoke("join_room", {
          hostIp,
          sessionPort,
          gameId: game.id,
        });
        appendLog(`Подключение к ${hostIp}:${sessionPort}`);
        renderAll();
      } catch (err) {
        showError(String(err));
      } finally {
        hideBusyOverlay();
        el.directJoinBtn.disabled = false;
      }
    });

    el.portholeJoinBtn.addEventListener("click", () =>
      joinByUniversalCode(el.portholeCodeInput.value, selectedGameId)
    );

    if (el.copyLinkBtnPro) {
      el.copyLinkBtnPro.addEventListener("click", async () => {
        await copyInviteNow("Ссылка приглашения скопирована", true);
      });
    }
    if (el.copyInviteBtnPro) {
      el.copyInviteBtnPro.addEventListener("click", async () => {
        await copyInviteNow("Код приглашения LM-… скопирован", false);
      });
    }

    el.portholeExposeBtn.addEventListener("click", async () => {
      const port = state?.session?.sessionPort;
      if (!port || el.portholeExposeBtn.disabled || isBusyOverlayVisible) return;
      el.portholeExposeBtn.disabled = true;
      showError("");
      showBusyOverlay(
        "Открытие туннеля Porthole…",
        "Подключение к сети Porthole… Подождите несколько секунд"
      );
      try {
        const gamePort = clampPort(el.gamePortInput?.value, 47584);
        portholeStatus = await invoke("porthole_expose", { port, gamePort });
        appendLog(
          portholeStatus.gameEndpoint
            ? ("Туннель Porthole открыт: код " + portholeStatus.shareCode + " (порт игры " + portholeStatus.gameEndpoint + ")")
            : ("Туннель Porthole открыт: код " + portholeStatus.shareCode)
        );
        lastInvitePayloadKey = "";
        await refreshCurrentInviteCode(getSelectedGame());
        renderAll();
      } catch (err) {
        showError(String(err));
      } finally {
        hideBusyOverlay();
        el.portholeExposeBtn.disabled = false;
      }
    });

    el.portholeStopBtn.addEventListener("click", async () => {
      if (el.portholeStopBtn.disabled) return;
      el.portholeStopBtn.disabled = true;
      showError("");
      try {
        tunnelStatus = await invoke("tunnel_stop");
        portholeStatus = await invoke("get_porthole_status");
        appendLog("Туннель остановлен");
        renderAll();
      } catch (err) {
        showError(String(err));
      } finally {
        el.portholeStopBtn.disabled = false;
      }
    });

    if (el.ptBarCopyBtn) {
      el.ptBarCopyBtn.addEventListener("click", async () => {
        const text =
          (state?.session?.status === "hosting" && currentInviteCode) ||
          portholeStatus?.shareCode ||
          "";
        if (!text) return;
        const ok = await copyTextToClipboard(text);
        if (ok) {
          showInfo(
            text.startsWith("LM-")
              ? "Код приглашения LM-… скопирован"
              : `Код Porthole скопирован: ${text}`
          );
        } else {
          showError("Не удалось скопировать код в буфер обмена");
        }
      });
    }

    if (el.ptBarJoinBtn) {
      el.ptBarJoinBtn.addEventListener("click", () => {
        const candidates = [
          el.quickInviteInput,
          el.sgJoinCodeInput,
          el.sgQuickJoinCodeInput,
          el.portholeCodeInput,
        ];
        const filled = candidates.find((inp) => inp && inp.value.trim().length > 0);
        if (filled) {
          joinByUniversalCode(filled.value, selectedGameId);
          return;
        }
        const preferred =
          uiSettings.uiMode === "pro"
            ? el.portholeCodeInput || el.quickInviteInput
            : el.quickInviteInput || el.sgJoinCodeInput;
        if (preferred) {
          preferred.focus();
          preferred.select();
        }
        showInfo("Вставьте код приглашения LM-… или SHARE_CODE Porthole и нажмите «Войти»");
      });
    }

    if (el.ptBarCloseBtn) {
      el.ptBarCloseBtn.addEventListener("click", async () => {
        if (el.ptBarCloseBtn.disabled) return;
        el.ptBarCloseBtn.disabled = true;
        showError("");
        try {
          tunnelStatus = await invoke("tunnel_stop");
          portholeStatus = await invoke("get_porthole_status");
          appendLog("Туннель закрыт вручную");
          showInfo("Туннель закрыт");
          renderAll();
        } catch (err) {
          showError(String(err));
        } finally {
          el.ptBarCloseBtn.disabled = false;
        }
      });
    }
    if (el.setInstallPortholeBtn) {
      el.setInstallPortholeBtn.addEventListener("click", async () => {
        if (isDownloadingBridge) return;
        el.setInstallPortholeBtn.disabled = true;
        isDownloadingBridge = true;
        try {
          await invoke("install_standalone_porthole");
          portholeStatus = await invoke("get_porthole_status");
          showInfo("Standalone SeStudio/porthole установлен");
          renderSettingsModalControls();
          renderTransportSelectors();
        } catch (err) {
          showError(String(err));
        } finally {
          isDownloadingBridge = false;
          el.setInstallPortholeBtn.disabled = false;
        }
      });
    }
    if (el.saveTunnelRelaysBtn) {
      el.saveTunnelRelaysBtn.addEventListener("click", async () => {
        const raw = String(el.tunnelRelayUrlsInput?.value || "");
        const list = raw
          .split(/[\s,;]+/)
          .map((s) => s.trim())
          .filter((s) => s.startsWith("https://"));
        uiSettings.tunnelRelayUrls = list;
        try {
          uiSettings = await invoke("save_ui_settings", { newSettings: uiSettings });
          if (draftSettings) {
            draftSettings.tunnelRelayUrls = [...(uiSettings.tunnelRelayUrls || [])];
          }
          showInfo(
            list.length
              ? `Сохранено своих релеев iroh: ${list.length}`
              : "Используются публичные релеи iroh по умолчанию"
          );
        } catch (err) {
          showError(String(err));
        }
      });
    }
    if (el.clipboardInviteJoinBtn) {
      el.clipboardInviteJoinBtn.addEventListener("click", () => {
        const code = detectedClipboardInvite;
        if (el.clipboardInviteBanner) el.clipboardInviteBanner.classList.add("hidden");
        if (code) joinByUniversalCode(code);
      });
    }
    if (el.clipboardInviteDismissBtn) {
      el.clipboardInviteDismissBtn.addEventListener("click", () => {
        dismissedClipboardInvite = detectedClipboardInvite;
        if (el.clipboardInviteBanner) el.clipboardInviteBanner.classList.add("hidden");
      });
    }
    async function checkClipboardForInvite() {
      if (!el.clipboardInviteBanner) return;
      try {
        const found = String((await invoke("read_clipboard_invite")) || "").trim();
        if (
          !found ||
          found === currentInviteCode ||
          found === dismissedClipboardInvite ||
          isJoiningCode ||
          state?.session?.status === "hosting" ||
          state?.session?.status === "joined" ||
          state?.session?.status === "joining"
        ) {
          return;
        }
        detectedClipboardInvite = found;
        if (el.clipboardInviteText) {
          el.clipboardInviteText.textContent = `В буфере найден код комнаты (${found.slice(0, 14)}…) — присоединиться?`;
        }
        el.clipboardInviteBanner.classList.remove("hidden");
      } catch {}
    }
    window.addEventListener("focus", checkClipboardForInvite);

    el.leaveOrCloseBtn.addEventListener("click", leaveOrCloseActiveRoom);

    el.copyAddrBtn.addEventListener("click", async () => {
      const txt = el.activeRoomAddr.textContent;
      if (txt && (await copyTextToClipboard(txt))) {
        showInfo(`Скопировано: ${txt}`);
      }
    });

    el.copyPortholeCodeBtn.addEventListener("click", async () => {
      const txt = el.portholeShareCodeText.textContent;
      if (txt && (await copyTextToClipboard(txt))) {
        showInfo(`Код Porthole скопирован: ${txt}`);
      }
    });

    el.syncModsBtn.addEventListener("click", syncModsNow);
    el.importModBtn.addEventListener("click", importModForSelectedGame);

    el.openModLibBtn.addEventListener("click", async () => {
      if (!modLibraryDir) return;
      try {
        await invoke("open_folder_in_explorer", { path: modLibraryDir });
      } catch (err) {
        showError(String(err));
      }
    });

    if (el.installSteamBridgeBtn) {
      el.installSteamBridgeBtn.addEventListener("click", async () => {
        if (isDownloadingBridge) return;
        isDownloadingBridge = true;
        showError("");
        el.installSteamBridgeBtn.disabled = true;
        el.installSteamBridgeBtn.textContent = "Скачивание…";
        showInfo("Загрузка Steam LAN-моста (gbe_fork) с GitHub…");
        try {
          const res = await invoke("install_steam_bridge");
          bridgesStatus = await invoke("get_bridges_status");
          lastLaunchModeGameId = null;
          const filesList = (res.installedFiles || []).join(", ");
          const msg = `Steam-мост установлен (${res.tagName}, ${res.variant}): ${filesList}`;
          showInfo(msg);
          appendLog(msg);
          renderAll();
        } catch (err) {
          showInfo("");
          showError(String(err));
        } finally {
          isDownloadingBridge = false;
          el.installSteamBridgeBtn.disabled = false;
          el.installSteamBridgeBtn.textContent = bridgesStatus?.steamBridgePresent
            ? "Обновить Steam"
            : "Авто Steam";
        }
      });
    }

    if (el.importSteamBridgeBtn) {
      el.importSteamBridgeBtn.addEventListener("click", async () => {
        showError("");
        try {
          const filePath = await invoke("pick_bridge_file");
          if (!filePath) return;
          el.importSteamBridgeBtn.disabled = true;
          el.importSteamBridgeBtn.textContent = "Импорт…";
          const res = await invoke("import_steam_bridge", { filePath });
          bridgesStatus = await invoke("get_bridges_status");
          lastLaunchModeGameId = null;
          const filesList = (res.installedFiles || []).join(", ");
          const msg = `Steam-мост импортирован (${res.variant}): ${filesList}`;
          showInfo(msg);
          appendLog(msg);
          renderAll();
        } catch (err) {
          showError(String(err));
        } finally {
          el.importSteamBridgeBtn.disabled = false;
          el.importSteamBridgeBtn.textContent = "Импорт Steam";
        }
      });
    }

    async function importEosBridgeWithButton(button, idleLabel) {
      if (!button || button.disabled) return;
      showError("");
      try {
        const filePath = await invoke("pick_bridge_file");
        if (!filePath) return;
        button.disabled = true;
        button.textContent = "Импорт…";
        const res = await invoke("import_eos_bridge", { filePath });
        bridgesStatus = await invoke("get_bridges_status");
        lastLaunchModeGameId = null;
        const filesList = (res.installedFiles || []).join(", ");
        const msg = `EOS-мост импортирован (${res.variant}): ${filesList}`;
        showInfo(msg);
        appendLog(msg);
        renderAll();
        if (!el.settingsModal.classList.contains("hidden")) {
          renderSettingsModalControls();
        }
      } catch (err) {
        showError(String(err));
      } finally {
        button.disabled = false;
        button.textContent = idleLabel;
      }
    }

    if (el.importEosBridgeBtn) {
      el.importEosBridgeBtn.addEventListener("click", () =>
        importEosBridgeWithButton(el.importEosBridgeBtn, "EOS (.7z)")
      );
    }

    if (el.setImportEosBridgeBtn) {
      el.setImportEosBridgeBtn.addEventListener("click", () =>
        importEosBridgeWithButton(el.setImportEosBridgeBtn, "Импорт EOS (.7z / .dll)")
      );
    }

    if (el.installBepInExBtn) {
      el.installBepInExBtn.addEventListener("click", async () => {
        if (isDownloadingBridge) return;
        isDownloadingBridge = true;
        showError("");
        el.installBepInExBtn.disabled = true;
        el.installBepInExBtn.textContent = "Скачивание…";
        showInfo("Загрузка BepInEx с GitHub…");
        try {
          const res = await invoke("install_bepinex_loader");
          bridgesStatus = await invoke("get_bridges_status");
          lastLaunchModeGameId = null;
          const msg = `BepInEx установлен (${res.variant}): ${res.preloaderDll}`;
          showInfo(msg);
          appendLog(msg);
          renderAll();
        } catch (err) {
          showInfo("");
          showError(String(err));
        } finally {
          isDownloadingBridge = false;
          el.installBepInExBtn.disabled = false;
          el.installBepInExBtn.textContent = "Авто BepInEx";
        }
      });
    }

    if (el.importBepInExBtn) {
      el.importBepInExBtn.addEventListener("click", async () => {
        showError("");
        try {
          const filePath = await invoke("pick_bridge_file");
          if (!filePath) return;
          el.importBepInExBtn.disabled = true;
          el.importBepInExBtn.textContent = "Импорт…";
          const res = await invoke("import_bepinex_loader", { filePath });
          bridgesStatus = await invoke("get_bridges_status");
          lastLaunchModeGameId = null;
          const msg = `BepInEx лоадер установлен (${res.variant}): ${res.preloaderDll}`;
          showInfo(msg);
          appendLog(msg);
          renderAll();
        } catch (err) {
          showError(String(err));
        } finally {
          el.importBepInExBtn.disabled = false;
          el.importBepInExBtn.textContent = "BepInEx (.zip)";
        }
      });
    }

    el.openSteamBridgeBtn.addEventListener("click", async () => {
      if (!bridgesStatus?.steamBridgeDir) return;
      try {
        await invoke("open_folder_in_explorer", { path: bridgesStatus.steamBridgeDir });
      } catch (err) {
        showError(String(err));
      }
    });

    if (el.openPortholeGuiBtn) {
      el.openPortholeGuiBtn.addEventListener("click", async () => {
        showError("");
        try {
          await invoke("open_porthole_gui");
          appendLog("Открыт интерфейс Porthole");
        } catch (err) {
          showError(String(err));
        }
      });
    }

    el.pickPortholeBtn.addEventListener("click", async () => {
      showError("");
      try {
        const res = await invoke("pick_porthole_exe");
        if (res) {
          portholeStatus = res;
          showInfo("Путь к porthole.exe сохранён");
          renderAll();
        }
      } catch (err) {
        showError(String(err));
      }
    });

    if (el.readBridgeLogBtn) {
      el.readBridgeLogBtn.addEventListener("click", async () => {
        showError("");
        try {
          const text = await invoke("read_bridge_log");
          el.logOutput.textContent = text;
          el.logOutput.scrollTop = el.logOutput.scrollHeight;
        } catch (err) {
          showError(String(err));
        }
      });
    }

    el.clearLogBtn.addEventListener("click", () => {
      el.logOutput.textContent = "";
    });

    // Settings Modal Wiring
    el.settingsBtn.addEventListener("click", () => openSettingsModal("appearance"));
    el.closeSettingsBtn.addEventListener("click", closeSettingsModal);
    el.cancelSettingsBtn.addEventListener("click", closeSettingsModal);
    el.settingsModal.addEventListener("click", (e) => {
      if (e.target === el.settingsModal) closeSettingsModal();
    });
    document.addEventListener("mousedown", (e) => {
      if (activeCtxMenu && !activeCtxMenu.contains(e.target)) {
        closeCustomCtxMenu();
      }
    }, true);
    window.addEventListener("blur", closeCustomCtxMenu);
    window.addEventListener("resize", closeCustomCtxMenu);

    document.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      if (isBusyOverlayVisible) return;
      if (isEditableContextTarget(e.target)) {
        openEditableContextMenu(e.target, e.clientX, e.clientY);
      } else {
        closeCustomCtxMenu();
      }
    }, true);
    document.addEventListener("keydown", (e) => {
      const key = (e.key || "").toLowerCase();
      if (
        e.key === "F5" ||
        e.key === "F12" ||
        ((e.ctrlKey || e.metaKey) && (key === "r" || key === "p" || key === "s" || key === "u" || key === "f" || key === "g")) ||
        ((e.ctrlKey || e.metaKey) && e.shiftKey && (key === "i" || key === "j" || key === "c" || key === "r")) ||
        (e.altKey && (e.key === "ArrowLeft" || e.key === "ArrowRight"))
      ) {
        e.preventDefault();
        return;
      }
      if (isBusyOverlayVisible) {
        e.preventDefault();
        return;
      }
      if (e.key === "Escape") {
        if (activeCtxMenu) {
          closeCustomCtxMenu();
          return;
        }
        if (!el.settingsModal.classList.contains("hidden")) {
          closeSettingsModal();
        }
      }
    }, true);

    el.setNavAppearance.addEventListener("click", () => setSettingsTab("appearance"));
    el.setNavTray.addEventListener("click", () => setSettingsTab("tray"));
    el.setNavNetwork.addEventListener("click", () => setSettingsTab("network"));

    el.setModeSimpleCard.addEventListener("click", () => {
      if (!draftSettings) return;
      draftSettings.uiMode = "simple";
      renderSettingsModalControls();
    });
    el.setModeProCard.addEventListener("click", () => {
      if (!draftSettings) return;
      draftSettings.uiMode = "pro";
      renderSettingsModalControls();
    });

    for (const card of el.presetCards) {
      card.addEventListener("click", () => {
        if (!draftSettings) return;
        draftSettings.themePreset = card.getAttribute("data-preset") || "1A_electric_cobalt";
        renderSettingsModalControls();
      });
    }

    bindColorPair(el.palBgColor, el.palBgHex, "bg");
    bindColorPair(el.palSurfaceColor, el.palSurfaceHex, "surface");
    bindColorPair(el.palBorderColor, el.palBorderHex, "border");
    bindColorPair(el.palTextColor, el.palTextHex, "text");
    bindColorPair(el.palAccentColor, el.palAccentHex, "accent");
    bindColorPair(el.palOkColor, el.palOkHex, "ok");

    el.chkMinimizeToTray.addEventListener("change", () => {
      if (draftSettings) draftSettings.minimizeToTray = el.chkMinimizeToTray.checked;
    });
    el.chkCheckUpdatesOnStart.addEventListener("change", () => {
      if (draftSettings) draftSettings.checkUpdatesOnStart = el.chkCheckUpdatesOnStart.checked;
    });
    if (el.chkExternalOverlayEnabled) {
      el.chkExternalOverlayEnabled.addEventListener("change", () => {
        if (draftSettings) draftSettings.externalOverlayEnabled = el.chkExternalOverlayEnabled.checked;
      });
    }
    if (el.selOverlayHotkey) {
      el.selOverlayHotkey.addEventListener("change", () => {
        if (draftSettings) draftSettings.overlayHotkey = el.selOverlayHotkey.value;
      });
    }
    if (el.selOverlayToastCorner) {
      el.selOverlayToastCorner.addEventListener("change", () => {
        if (draftSettings) draftSettings.overlayToastCorner = el.selOverlayToastCorner.value;
      });
    }
    if (el.openOverlayNowBtn) {
      el.openOverlayNowBtn.addEventListener("click", async () => {
        try {
          await invoke("set_overlay_interactive", { interactive: true, tab: "lobby" });
        } catch (err) {
          showError(String(err));
        }
      });
    }
    if (el.testOverlayToastBtn) {
      el.testOverlayToastBtn.addEventListener("click", async () => {
        try {
          await invoke("trigger_test_overlay_toast");
        } catch (err) {
          showError(String(err));
        }
      });
    }

    // Room Mini-Chat & Achievements Modal
    const submitChatNow = async () => {
      if (!el.sgChatInput) return;
      const text = el.sgChatInput.value.trim();
      if (!text) return;
      try {
        state = await invoke("send_chat_message", { text, kind: "chat" });
        el.sgChatInput.value = "";
        renderRoomChat(state?.session);
      } catch (err) {
        showError(String(err));
      }
    };
    if (el.sgChatSendBtn) el.sgChatSendBtn.addEventListener("click", submitChatNow);
    if (el.sgChatForm) {
      el.sgChatForm.addEventListener("submit", (ev) => {
        ev.preventDefault();
        submitChatNow();
      });
    }
    if (el.sgShareConfigBtn) {
      el.sgShareConfigBtn.addEventListener("click", async () => {
        const g = getSelectedGame();
        const name = g?.inspection?.gameName || state?.session?.gameName || "Игра";
        const tr = uiSettings.hostTransport || "iroh";
        const mods = g?.inspection?.modManifest?.mods?.length || 0;
        const text = `Конфиг: ${name} · транспорт ${tr} · модов ${mods}`;
        try {
          state = await invoke("send_chat_message", { text, kind: "config" });
          renderRoomChat(state?.session);
          showInfo("Конфиг отправлен в чат комнаты");
        } catch (err) {
          showError(String(err));
        }
      });
    }
    if (el.sgAchievementsBtn) {
      el.sgAchievementsBtn.addEventListener("click", () => {
        const g = getSelectedGame();
        if (g) openAchievementsModal(g);
      });
    }
    if (el.closeAchModalBtn) {
      el.closeAchModalBtn.addEventListener("click", () => {
        if (el.achievementsModal) el.achievementsModal.classList.add("hidden");
      });
    }

    // --- v0.7.0: History & Friends Modal, Repeat Bar, Save Slots, Custom Cover, Ready Check & Sync Start ---
    const openHistoryModal = async (tab = "sessions") => {
      if (!el.historyModal) return;
      const isFriends = tab === "friends";
      el.histTabSessionsBtn?.classList.toggle("active", !isFriends);
      el.histTabFriendsBtn?.classList.toggle("active", isFriends);
      el.histPaneSessions?.classList.toggle("hidden", isFriends);
      el.histPaneFriends?.classList.toggle("hidden", !isFriends);
      el.clearHistoryBtn?.classList.toggle("hidden", isFriends);
      el.historyModal.classList.remove("hidden");
      await refreshPlayHistory();
      renderHistoryModal();
    };
    el.openHistoryBtn?.addEventListener("click", () => openHistoryModal("sessions"));
    el.libRepeatOpenHistoryBtn?.addEventListener("click", () => openHistoryModal("sessions"));
    el.closeHistoryModalBtn?.addEventListener("click", () => el.historyModal?.classList.add("hidden"));
    el.historyModal?.addEventListener("click", (ev) => {
      if (ev.target === el.historyModal) el.historyModal.classList.add("hidden");
    });
    el.histTabSessionsBtn?.addEventListener("click", () => openHistoryModal("sessions"));
    el.histTabFriendsBtn?.addEventListener("click", () => openHistoryModal("friends"));
    el.clearHistoryBtn?.addEventListener("click", async () => {
      try {
        playHistory = await invoke("clear_session_history");
        renderHistoryModal();
        renderRepeatBar();
        showInfo("Журнал каток очищен");
      } catch (err) {
        showError(String(err));
      }
    });
    el.libRepeatBtn?.addEventListener("click", () => {
      const sessions = playHistory?.sessions || [];
      const last = sessions.find((s) => s.role !== "solo") || sessions[0];
      repeatSessionEntry(last);
    });

    const uploadCustomCover = async () => {
      const g = getSelectedGame();
      if (!g) return;
      el.sgMoreMenu?.classList.add("hidden");
      try {
        const updated = await invoke("pick_and_set_custom_cover", { gameId: g.id });
        if (updated) {
          const oldPath = uiSettings?.customCovers?.[g.id];
          if (oldPath) artworkCache.delete(oldPath);
          uiSettings = updated;
          const newPath = uiSettings?.customCovers?.[g.id];
          if (newPath) artworkCache.delete(newPath);
          renderAll();
          showInfo(`Обложка для «${g.inspection.gameName}» обновлена`);
        }
      } catch (err) {
        showError(String(err));
      }
    };
    el.sgQuickCoverBtn?.addEventListener("click", uploadCustomCover);
    el.sgUploadCoverBtn?.addEventListener("click", uploadCustomCover);
    el.sgClearCoverBtn?.addEventListener("click", async () => {
      const g = getSelectedGame();
      if (!g) return;
      el.sgMoreMenu?.classList.add("hidden");
      try {
        const oldPath = uiSettings?.customCovers?.[g.id];
        if (oldPath) artworkCache.delete(oldPath);
        uiSettings = await invoke("clear_custom_cover", { gameId: g.id });
        renderAll();
        showInfo("Своя обложка сброшена");
      } catch (err) {
        showError(String(err));
      }
    });

    el.sgSaveSlotSelect?.addEventListener("change", async () => {
      const g = getSelectedGame();
      if (!g) return;
      const slotId = el.sgSaveSlotSelect.value;
      try {
        currentSaveSlots = await invoke("switch_save_slot", { gameId: g.id, slotId });
        await refreshSaveStatus(g.id);
        const activeSlot = (currentSaveSlots.slots || []).find((s) => s.id === currentSaveSlots.activeSlotId);
        showInfo(`Активный мир: «${activeSlot?.name || slotId}»`);
      } catch (err) {
        showError(String(err));
        renderSimpleSaveBlock();
      }
    });
    el.sgNewSlotBtn?.addEventListener("click", () => {
      el.sgNewSlotForm?.classList.toggle("hidden");
      if (el.sgNewSlotForm && !el.sgNewSlotForm.classList.contains("hidden")) {
        el.sgNewSlotNameInput.value = "";
        el.sgNewSlotNameInput.focus();
      }
    });
    el.sgNewSlotCreateCancelBtn?.addEventListener("click", () => {
      el.sgNewSlotForm?.classList.add("hidden");
    });
    el.sgNewSlotCreateConfirmBtn?.addEventListener("click", async () => {
      const g = getSelectedGame();
      const name = String(el.sgNewSlotNameInput?.value || "").trim();
      if (!g || !name) return;
      try {
        currentSaveSlots = await invoke("create_save_slot", {
          gameId: g.id,
          name,
          copyCurrent: false,
        });
        el.sgNewSlotForm?.classList.add("hidden");
        renderSimpleSaveBlock();
        showInfo(`Создан слот сохранения «${name}»`);
      } catch (err) {
        showError(String(err));
      }
    });
    el.sgDelSlotBtn?.addEventListener("click", async () => {
      const g = getSelectedGame();
      if (!g) return;
      const activeId = currentSaveSlots?.activeSlotId || "default";
      if (activeId === "default") {
        showInfo("Основной слот удалить нельзя — выберите пользовательский слот.");
        return;
      }
      try {
        await invoke("switch_save_slot", { gameId: g.id, slotId: "default" });
        currentSaveSlots = await invoke("delete_save_slot", { gameId: g.id, slotId: activeId });
        await refreshSaveStatus(g.id);
        renderSimpleSaveBlock();
        showInfo("Пользовательский слот удалён");
      } catch (err) {
        showError(String(err));
      }
    });
    el.chkAsyncCoopRelay?.addEventListener("change", async () => {
      uiSettings.asyncCoopRelay = Boolean(el.chkAsyncCoopRelay.checked);
      try {
        uiSettings = await invoke("save_ui_settings", { newSettings: uiSettings });
        showInfo(
          uiSettings.asyncCoopRelay
            ? "Эстафета мира включена: при выходе хоста сейв автоматически передастся друзьям"
            : "Эстафета мира отключена"
        );
      } catch (err) {
        showError(String(err));
      }
    });

    const publishLocalPreflight = async (gameId, readyFlag) => {
      if (!gameId) return;
      try {
        state = await invoke("set_peer_ready", {
          gameId,
          ready: Boolean(readyFlag),
          autoJoinLobby: Boolean(el.chkAutoJoinLobby?.checked ?? true),
        });
        renderAll();
      } catch {}
    };
    el.sgReadyBtn?.addEventListener("click", async () => {
      const g = getSelectedGame();
      if (!g) return;
      localPeerReady = !localPeerReady;
      await publishLocalPreflight(g.id, localPeerReady);
    });
    el.chkAutoJoinLobby?.addEventListener("change", async () => {
      const g = getSelectedGame();
      if (!g) return;
      await publishLocalPreflight(g.id, localPeerReady);
    });
    el.sgSyncStartBtn?.addEventListener("click", async () => {
      try {
        state = await invoke("trigger_sync_start");
        showInfo("Сигнал синхронного старта отправлен участникам!");
        renderAll();
        if (!runningGameStatus.running && el.sgLaunchBtn) {
          el.sgLaunchBtn.click();
        }
      } catch (err) {
        showError(String(err));
      }
    });

    el.resetPaletteBtn.addEventListener("click", () => {
      if (!draftSettings) return;
      draftSettings.themePreset = "1A_electric_cobalt";
      draftSettings.customPalette = { ...PRESET_PALETTES["1A_electric_cobalt"] };
      renderSettingsModalControls();
    });

    el.importPaletteBtn.addEventListener("click", () => {
      el.paletteImportRow.classList.toggle("hidden");
      if (!el.paletteImportRow.classList.contains("hidden")) {
        el.paletteImportInput.focus();
      }
    });

    el.applyPaletteImportBtn.addEventListener("click", async () => {
      if (!draftSettings) return;
      showError("");
      try {
        const pal = await invoke("decode_palette_code", { code: el.paletteImportInput.value });
        draftSettings.customPalette = pal;
        draftSettings.themePreset = "custom";
        el.paletteImportRow.classList.add("hidden");
        renderSettingsModalControls();
        showInfo("Код палитры применён к предпросмотру");
      } catch (err) {
        showError(String(err));
      }
    });

    el.copyPaletteBtn.addEventListener("click", async () => {
      if (!draftSettings) return;
      try {
        const code = await invoke("encode_palette_code", {
          palette: getActivePaletteForSettings(draftSettings),
        });
        if (await copyTextToClipboard(code)) {
          showInfo(`Код палитры скопирован: ${code}`);
        } else {
          showError("Не удалось скопировать код палитры в буфер обмена");
        }
      } catch (err) {
        showError(String(err));
      }
    });

    el.saveSettingsBtn.addEventListener("click", async () => {
      if (!draftSettings) return;
      showError("");
      try {
        uiSettings = await invoke("save_ui_settings", { newSettings: draftSettings });
        applySettingsToUi();
        closeSettingsModal();
        showInfo("Настройки интерфейса и палитры сохранены");
        renderAll();
      } catch (err) {
        showError(String(err));
      }
    });

    el.checkUpdatesNowBtn.addEventListener("click", () => runUpdateCheck(true));
    if (el.installUpdateNowBtn) {
      el.installUpdateNowBtn.addEventListener("click", installUpdateNow);
    }
    el.openReleasePageBtn.addEventListener("click", async () => {
      if (!updateResult?.releaseUrl) return;
      try {
        await invoke("open_release_url", { url: updateResult.releaseUrl });
      } catch (err) {
        showError(String(err));
      }
    });

    el.setOpenBridgesFolderBtn.addEventListener("click", async () => {
      if (!bridgesStatus?.steamBridgeDir) return;
      try {
        await invoke("open_folder_in_explorer", { path: bridgesStatus.steamBridgeDir });
      } catch (err) {
        showError(String(err));
      }
    });

    el.setOpenProModeBtn.addEventListener("click", async () => {
      closeSettingsModal();
      await switchUiModeImmediate("pro");
      if (getSelectedGame()) {
        setTab("diag");
      }
    });

    if (el.runNetDiagBtn) {
      el.runNetDiagBtn.addEventListener("click", () => runNetworkSelfTest(el.runNetDiagBtn));
    }
    if (el.setRunNetDiagBtn) {
      el.setRunNetDiagBtn.addEventListener("click", () => runNetworkSelfTest(el.setRunNetDiagBtn));
    }
    if (el.avAddExclusionsBtn) {
      el.avAddExclusionsBtn.addEventListener("click", addAvExclusionsNow);
    }
    if (el.fwAddRulesBtn) {
      el.fwAddRulesBtn.addEventListener("click", addFirewallRulesNow);
    }
    if (el.fwCheckRulesBtn) {
      el.fwCheckRulesBtn.addEventListener("click", refreshFirewallStatus);
    }
    if (el.fwOpenSettingsBtn) {
      el.fwOpenSettingsBtn.addEventListener("click", async () => {
        try {
          await invoke("open_firewall_settings");
        } catch (err) {
          setFwStatus(String(err), false);
        }
      });
    }
    if (el.diagFirewallBtn) {
      el.diagFirewallBtn.addEventListener("click", () => openSettingsModal("network"));
    }
    if (el.clearRuntimeCacheBtn) {
      el.clearRuntimeCacheBtn.addEventListener("click", async () => {
        if (!selectedGameId) {
          showError("Сначала выберите игру.");
          return;
        }
        el.clearRuntimeCacheBtn.disabled = true;
        try {
          const msg = await invoke("clear_game_runtime_cache", { gameId: selectedGameId });
          showInfo(msg);
          appendLog(msg);
        } catch (err) {
          showError(String(err));
        } finally {
          el.clearRuntimeCacheBtn.disabled = false;
        }
      });
    }
    if (el.exportDiagBundleBtn) {
      el.exportDiagBundleBtn.addEventListener("click", () =>
        exportReportBundle({ summary: "Ручная выгрузка из вкладки Диагностика" })
      );
    }
    if (el.crashExportBundleBtn) {
      el.crashExportBundleBtn.addEventListener("click", () =>
        exportReportBundle({
          gameId: lastCrashReport?.gameId || selectedGameId || null,
          exitCode: lastCrashReport?.exitCode ?? null,
          elapsedSecs: lastCrashReport?.elapsedSecs ?? null,
          summary: lastCrashReport?.summary || null,
        })
      );
    }
    if (el.avOpenDefenderBtn) {
      el.avOpenDefenderBtn.addEventListener("click", async () => {
        try {
          await invoke("open_defender_settings");
        } catch (err) {
          setAvStatus(String(err), false);
        }
      });
    }
    if (el.avCopyPathsBtn) {
      el.avCopyPathsBtn.addEventListener("click", async () => {
        if (!avExclusionPaths.length) {
          setAvStatus("Нет путей для копирования", false);
          return;
        }
        const ok = await copyTextToClipboard(avExclusionPaths.join("\r\n"));
        if (ok) {
          setAvStatus("Пути скопированы — вставьте их в исключения вашего антивируса", true);
        } else {
          setAvStatus("Не удалось скопировать пути в буфер обмена", false);
        }
      });
    }
    refreshAvPaths();
    if (el.crashDismissBtn) {
      el.crashDismissBtn.addEventListener("click", hideCrashGuard);
    }
    if (el.crashLaunchVanillaBtn) {
      el.crashLaunchVanillaBtn.addEventListener("click", async () => {
        const targetId = lastCrashReport?.gameId || selectedGameId;
        if (!targetId || el.crashLaunchVanillaBtn.disabled) return;
        el.crashLaunchVanillaBtn.disabled = true;
        uiSettings.modProfiles = uiSettings.modProfiles || {};
        uiSettings.modProfiles[targetId] = "vanilla";
        try {
          uiSettings = await invoke("save_ui_settings", { newSettings: uiSettings });
          const targetGame = state?.games?.find((g) => g.id === targetId);
          const launchMode = targetGame
            ? chooseGameCompatibility(targetGame.inspection).mode
            : "direct";
          const gamePort = clampPort(el.gamePortInput?.value, 47584);
          renderAll();
          await invoke("launch_game", {
            gameId: targetId,
            launchMode,
            gamePort,
            enableOverlay: el.steamOverlayCheck ? el.steamOverlayCheck.checked : true,
            enableOfflineCloudPatch: el.offlineCloudPatchCheck ? el.offlineCloudPatchCheck.checked : true,
            modProfile: "vanilla",
          });
          hideCrashGuard();
          showInfo("Игра запущена в профиле Ванилла (без модов)");
        } catch (err) {
          showError(String(err));
        } finally {
          el.crashLaunchVanillaBtn.disabled = false;
        }
      });
    }
    if (el.crashRestoreSaveBtn) {
      el.crashRestoreSaveBtn.addEventListener("click", async () => {
        const targetId = lastCrashReport?.gameId || selectedGameId;
        const latest =
          crashGuardSaveStatus?.snapshots?.[0] ||
          (targetId === selectedGameId ? currentSaveStatus?.snapshots?.[0] : null);
        if (!targetId || !latest || el.crashRestoreSaveBtn.disabled) return;
        el.crashRestoreSaveBtn.disabled = true;
        try {
          const count = await invoke("restore_save_snapshot", {
            gameId: targetId,
            snapshotId: latest.id,
          });
          await refreshSaveStatus(targetId);
          hideCrashGuard();
          showInfo(`Откат выполнен: восстановлено файлов ${count}`);
        } catch (err) {
          showError(String(err));
        } finally {
          el.crashRestoreSaveBtn.disabled = false;
        }
      });
    }

    await listen("game-crash-detected", (event) => {
      showCrashGuard(event.payload);
      if (event.payload?.gameName) {
        appendLog(`Crash Guard: «${event.payload.gameName}» завершилась (код 0x${(event.payload.exitCode || 0).toString(16)})`);
      }
    });
    await listen("app-update-progress", (event) => {
      const p = event.payload;
      if (p?.detail) {
        setUpdateProgress(`${p.detail} (${p.percent ?? 0}%)`, null);
      }
    });
    await listen("achievements-updated", (event) => {
      const g = getSelectedGame();
      if (g && (!event.payload || event.payload === g.id)) {
        refreshAchievementsBadge(g, true);
      }
    });
    await listen("overlay-toast", (event) => {
      const p = event.payload;
      if (p?.title) {
        showInfo(p.title);
      }
    });
    await listen("workshop-sync-toast", (event) => {
      const p = event.payload;
      if (!p?.message) return;
      if (p.level === "error") showError(p.message);
      else showInfo(p.message);
    });
    await listen("workshop-sync-progress", (event) => {
      const p = event.payload;
      if (!p) return;
      workshopSyncState = {
        ready: Number(p.ready) || 0,
        total: Number(p.total) || 0,
        downloading: Boolean(p.downloading),
        currentTitle: String(p.currentTitle || ""),
      };
      if (typeof renderAll === "function") {
        renderAll();
      }
    });
    await listen("play-history-updated", (event) => {
      if (event.payload) {
        playHistory = event.payload;
        renderRepeatBar();
        renderLibraryGrid();
        if (currentView === "game") {
          const g = getSelectedGame();
          if (g) renderSimpleGameView(g);
        }
        if (el.historyModal && !el.historyModal.classList.contains("hidden")) {
          renderHistoryModal();
        }
      }
    });
    await listen("saves-updated", (event) => {
      const gid = event.payload?.gameId;
      if (gid && gid === selectedGameId) {
        refreshSaveStatus(gid);
        refreshSaveSlots(gid);
      }
    });
    await listen("async-coop-relayed", (event) => {
      const sn = event.payload?.slotName || "Основной мир";
      showInfo(`Эстафета мира: обновлённый мир «${sn}» опубликован для друзей`);
    });
    await listen("sync-start-triggered", async (event) => {
      const p = event.payload || {};
      const nonce = Number(p.nonce) || 0;
      if (nonce <= lastAutoJoinedSyncNonce) return;
      lastAutoJoinedSyncNonce = nonce;
      if (state?.session?.status !== "joined") return;
      if (el.chkAutoJoinLobby && !el.chkAutoJoinLobby.checked) {
        showInfo("Хост начал синхронный старт комнаты!");
        return;
      }
      const gid = p.gameId || selectedGameId;
      if (!gid) return;
      if (runningGameStatus.running && p.lobbyId) {
        try {
          await invoke("join_running_game_lobby", { gameId: gid, lobbyId: p.lobbyId });
          showInfo("Синхронный старт: выполнен вход в лобби хоста");
        } catch (err) {
          showError(String(err));
        }
      } else if (el.sgLaunchBtn && !isLaunchingGame) {
        showInfo("Синхронный старт: запускаем игру…");
        el.sgLaunchBtn.click();
      }
    });

    // Daemon events
    await listen("daemon-state", (event) => {
      const nextState = event.payload;
      const nextStatus = nextState?.session?.status || "idle";
      const becameActive =
        (!prevSessionStatus || prevSessionStatus === "idle") &&
        (nextStatus === "hosting" || nextStatus === "joined");
      const becameIdle =
        prevSessionStatus && prevSessionStatus !== "idle" && nextStatus === "idle";
      const statusChanged = prevSessionStatus !== nextStatus;
      prevSessionStatus = nextStatus;
      state = nextState;
      renderAll();
      if (becameActive && nextState?.session?.gameId) {
        localPeerReady = false;
        publishLocalPreflight(nextState.session.gameId, false);
      }
      if (becameIdle) {
        localPeerReady = false;
        lastAutoJoinedSyncNonce = 0;
        lastAutoJoinedLobbyId = "";
      }
      if (
        nextStatus === "joined" &&
        nextState?.session?.gameLobbyId &&
        nextState.session.gameLobbyId !== lastAutoJoinedLobbyId &&
        el.chkAutoJoinLobby?.checked &&
        runningGameStatus.running &&
        nextState.session.gameId
      ) {
        lastAutoJoinedLobbyId = nextState.session.gameLobbyId;
        invoke("join_running_game_lobby", {
          gameId: nextState.session.gameId,
          lobbyId: nextState.session.gameLobbyId,
        })
          .then(() => showInfo("Авто-вход в открывшееся лобби хоста"))
          .catch(() => {});
      }
      if (statusChanged) {
        invoke("get_photon_status")
          .then((st) => {
            photonStatus = st;
            renderAll();
          })
          .catch(() => {});
      }
      // Keep active host ("expose") tunnel alive across room close / game switches so
      // creating the next room reuses it immediately; only stop client ("connect") tunnels.
      if (
        becameIdle &&
        (portholeStatus?.activeMode === "connect" ||
          (tunnelStatus?.provider === "iroh" && tunnelStatus.activeMode === "connect"))
      ) {
        stopPortholeBestEffort().then(() => {
          renderAll();
        });
      }
    });

    await listen("daemon-log", (event) => {
      if (event.payload && event.payload.message) {
        appendLog(event.payload.message);
      }
    });

    await listen("bridge-download-progress", (event) => {
      if (isDownloadingBridge && event.payload) {
        showInfo(String(event.payload));
      }
    });

    // Load UI settings before bootstrap render
    try {
      const loaded = await invoke("get_ui_settings");
      if (loaded) {
        uiSettings = loaded;
        if (
          uiSettings.hostTransport !== "iroh" &&
          uiSettings.hostTransport !== "porthole" &&
          uiSettings.hostTransport !== "direct"
        ) {
          uiSettings.hostTransport = "iroh";
        }
        if (uiSettings.hostTransport === "direct") {
          uiSettings.hostAdapterIp = "";
        } else if (typeof uiSettings.hostAdapterIp === "string" && uiSettings.hostAdapterIp) {
          uiSettings.hostTransport = "direct";
          uiSettings.hostAdapterIp = "";
        } else if (typeof uiSettings.hostAdapterIp !== "string") {
          uiSettings.hostAdapterIp = "";
        }
      }
    } catch {}
    applySettingsToUi();

    try {
      const boot = await invoke("get_bootstrap_info");
      if (boot.instanceId > 1) {
        el.instanceBadge.textContent = `#${boot.instanceId}`;
        el.instanceBadge.classList.remove("hidden");
        document.title = `LocalMulti (#${boot.instanceId})`;
      }
      adapters = boot.adapters || [];
      state = boot.state;
      prevSessionStatus = state?.session?.status || "idle";
      portholeStatus = boot.porthole;
      bridgesStatus = boot.bridges;
      try {
        photonStatus = await invoke("get_photon_status");
      } catch {}
      populateAdapters(state.bindIp);

      if (!state.broadcastAddrs || state.broadcastAddrs.length === 0) {
        const recommendedBroadcasts = adapters
          .filter((a) => a.isRecommended && a.broadcastIp)
          .map((a) => a.broadcastIp);
        if (recommendedBroadcasts.length > 0) {
          state = await invoke("set_profile", {
            playerName: state.playerName || "Игрок",
            bindIp: state.bindIp || "0.0.0.0",
            broadcastAddrs: recommendedBroadcasts,
            localLoopbackDiscovery: Boolean(state.localLoopbackDiscovery),
          });
        }
      }

      setDaemonStatus(true, "Сервис активен");
      appendLog(`Демон LocalMulti запущен (discovery UDP:${state.discoveryPort})`);
      try {
        playHistory = await invoke("get_play_history");
      } catch {}
      renderRepeatBar();
      renderAll();

      let lastTunnelPollSig = "";
      setInterval(() => {
        if (document.hidden) return;
        if (selectedGameId && currentView === "game") {
          refreshRunningGameStatus(selectedGameId);
        }
        invoke("get_tunnel_status")
          .then((st) => {
            const sig = st
              ? `${st.provider || ""}|${st.activeMode || ""}|${st.connectionKind || ""}|${st.rttMs ?? ""}|${st.shareToken || ""}`
              : "";
            tunnelStatus = st;
            if (sig !== lastTunnelPollSig) {
              lastTunnelPollSig = sig;
              renderPortholeTunnelBar();
              renderTransportSelectors();
              if (selectedGameId && currentView === "game" && uiSettings.uiMode !== "pro") {
                const g = getSelectedGame();
                if (g) renderSimpleGameView(g);
              }
            }
          })
          .catch(() => {});
      }, 2500);

      const handleDeepLinkInvite = async (rawCode) => {
        const text = String(rawCode || "").trim();
        const m = text.match(/localmulti:\/\/join\/(LM-[A-Za-z0-9_-]{8,})|(LM-[A-Za-z0-9_-]{8,})/i);
        let code = m ? (m[1] || m[2] || "") : "";
        if (!code) return;
        if (/^lm-/i.test(code)) {
          code = "LM-" + code.slice(3);
        }
        const activeStatus = state?.session?.status;
        if (activeStatus === "hosting" || activeStatus === "joined") {
          if (code === currentInviteCode) {
            showInfo("Вы уже находитесь в этой комнате");
            return;
          }
          detectedClipboardInvite = code;
          if (el.clipboardInviteText) {
            el.clipboardInviteText.textContent = `Получена новая ссылка приглашения (${code.slice(0, 14)}…) — переключиться?`;
          }
          if (el.clipboardInviteBanner) {
            el.clipboardInviteBanner.classList.remove("hidden");
          }
          return;
        }
        dismissedClipboardInvite = "";
        detectedClipboardInvite = "";
        if (el.clipboardInviteBanner) {
          el.clipboardInviteBanner.classList.add("hidden");
        }
        await joinByUniversalCode(code, null);
      };

      await listen("deep-link-invite", async (event) => {
        const incoming = String(event?.payload || "").trim();
        try {
          await invoke("take_pending_deep_link_invite");
        } catch {}
        if (incoming) {
          await handleDeepLinkInvite(incoming);
        }
      });

      try {
        const pendingInvite = await invoke("take_pending_deep_link_invite");
        if (pendingInvite) {
          await handleDeepLinkInvite(pendingInvite);
        }
      } catch {}

      if (uiSettings.checkUpdatesOnStart) {
        runUpdateCheck(false);
      }
      initPluginsAndEngineUi();
    } catch (err) {
      setDaemonStatus(false, "Ошибка сервиса");
      showError(`Не удалось подключиться к localmulti-daemon: ${err}`);
    }
  }

  // --- v1.0.0 Plugins, Registries, Engine Switcher & CSP-safe UiNode renderer ---
  function riskBadgeLabel(risk) {
    switch (risk) {
      case "green": return { label: "Зелёный", cls: "badge badge-ok" };
      case "low": return { label: "Низкий", cls: "badge badge-ok" };
      case "medium": return { label: "Средний", cls: "badge badge-accent" };
      case "elevated": return { label: "Повышенный", cls: "badge badge-warn" };
      case "high": return { label: "Высокий", cls: "badge badge-err" };
      default: return { label: "Данные", cls: "badge" };
    }
  }

  function buildUiNodeEl(pluginId, node, onInvoke) {
    if (!node || typeof node !== "object") return null;
    if (node.type === "group") {
      const wrap = document.createElement("div");
      wrap.className = "plugin-group" + (node.direction === "row" ? " plugin-group-row" : "");
      if (node.title) {
        const title = document.createElement("strong");
        title.textContent = String(node.title);
        wrap.appendChild(title);
      }
      for (const ch of node.children || []) {
        const childEl = buildUiNodeEl(pluginId, ch, onInvoke);
        if (childEl) wrap.appendChild(childEl);
      }
      return wrap;
    }
    if (node.type === "text") {
      const p = document.createElement("span");
      p.className = node.muted ? "muted" : "";
      p.textContent = String(node.text || "");
      return p;
    }
    if (node.type === "badge") {
      const b = document.createElement("span");
      const tone = node.tone === "ok" ? "badge-ok" : node.tone === "warn" ? "badge-warn" : node.tone === "err" ? "badge-err" : "badge-accent";
      b.className = `badge ${tone}`;
      b.textContent = String(node.label || "");
      return b;
    }
    if (node.type === "button") {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = node.variant === "primary" ? "btn btn-primary btn-sm" : node.variant === "danger" ? "btn btn-danger btn-sm" : "btn btn-secondary btn-sm";
      btn.textContent = String(node.label || "Действие");
      btn.disabled = Boolean(node.disabled);
      btn.addEventListener("click", () => onInvoke(pluginId, node.action_id, {}));
      return btn;
    }
    if (node.type === "toggle") {
      const lbl = document.createElement("label");
      lbl.className = "side-check-row";
      const chk = document.createElement("input");
      chk.type = "checkbox";
      chk.checked = Boolean(node.checked);
      chk.addEventListener("change", () => onInvoke(pluginId, node.action_id, { checked: chk.checked }));
      const span = document.createElement("span");
      span.textContent = String(node.label || "");
      lbl.append(chk, span);
      return lbl;
    }
    if (node.type === "progress") {
      const wrap = document.createElement("div");
      const lbl = document.createElement("div");
      lbl.className = "muted";
      lbl.textContent = `${String(node.label || "")} (${node.value || 0}/${node.max || 100})`;
      const prog = document.createElement("progress");
      prog.max = Math.max(1, Number(node.max) || 100);
      prog.value = Math.min(prog.max, Math.max(0, Number(node.value) || 0));
      wrap.append(lbl, prog);
      return wrap;
    }
    if (node.type === "kv_list") {
      const list = document.createElement("div");
      list.className = "kv-list";
      for (const kv of node.items || []) {
        const row = document.createElement("div");
        row.className = "kv-row";
        const k = document.createElement("span");
        k.className = "muted";
        k.textContent = String(kv.key || "");
        const v = document.createElement("span");
        v.className = "mono";
        v.textContent = String(kv.value || "");
        row.append(k, v);
        list.appendChild(row);
      }
      return list;
    }
    return null;
  }

  function renderPluginUiNodes(container, contributions, onInvoke) {
    if (!container) return;
    container.textContent = "";
    const list = Array.isArray(contributions) ? contributions : [];
    let added = 0;
    for (const c of list) {
      for (const node of c.nodes || []) {
        const elNode = buildUiNodeEl(c.plugin_id, node, onInvoke);
        if (elNode) {
          container.appendChild(elNode);
          added += 1;
        }
      }
    }
    container.classList.toggle("hidden", added === 0);
  }

  function initPluginsAndEngineUi() {
    const selEngine = document.getElementById("selGameBridgeEngine");
    const safeBadge = document.getElementById("pluginsSafeModeBadge");
    const listEl = document.getElementById("pluginsList");
    const regListEl = document.getElementById("pluginRegistriesList");
    const statusEl = document.getElementById("pluginsStatusText");
    const pkgInput = document.getElementById("pluginPackagePathInput");
    const installBtn = document.getElementById("pluginInstallBtn");
    const regInput = document.getElementById("pluginRegistryInput");
    const addRegBtn = document.getElementById("pluginAddRegistryBtn");
    const gameSlotEl = document.getElementById("pluginSlotGameActions");

    const setPlugStatus = (msg) => {
      if (!statusEl) return;
      statusEl.textContent = msg || "";
      statusEl.classList.toggle("hidden", !msg);
    };

    const renderPlugins = (snap) => {
      if (!snap) return;
      if (safeBadge) {
        safeBadge.textContent = snap.safeMode ? "Safe Mode" : "Обычный режим";
        safeBadge.className = snap.safeMode ? "badge badge-warn mono" : "badge badge-ok mono";
      }
      if (selEngine) {
        for (const opt of Array.from(selEngine.querySelectorAll("option[data-plugin]"))) {
          opt.remove();
        }
        for (const bp of snap.bridgeProviders || []) {
          const opt = document.createElement("option");
          opt.value = `plugin:${bp.manifest.id}`;
          opt.textContent = `Плагин: ${bp.manifest.name}`;
          opt.dataset.plugin = "1";
          selEngine.appendChild(opt);
        }
        if (selectedGameId && uiSettings?.gameBridgeEngines) {
          selEngine.value = uiSettings.gameBridgeEngines[selectedGameId] || "auto";
        }
      }
      if (listEl) {
        listEl.textContent = "";
        if (!snap.plugins || snap.plugins.length === 0) {
          const empty = document.createElement("div");
          empty.className = "muted";
          empty.textContent = snap.safeMode
            ? "Плагины отключены (--safe-mode)."
            : "Установленных плагинов пока нет.";
          listEl.appendChild(empty);
        } else {
          for (const p of snap.plugins) {
            const row = document.createElement("div");
            row.className = "plugin-item";
            const meta = document.createElement("div");
            meta.className = "plugin-item-meta";
            const titleRow = document.createElement("div");
            titleRow.className = "plugin-item-title";
            const nameEl = document.createElement("span");
            nameEl.textContent = `${p.manifest.name} v${p.manifest.version}`;
            const rb = riskBadgeLabel(p.maxRisk);
            const badge = document.createElement("span");
            badge.className = rb.cls;
            badge.textContent = rb.label;
            titleRow.append(nameEl, badge);
            const sub = document.createElement("div");
            sub.className = "plugin-item-sub";
            sub.textContent = p.loadError || p.manifest.description || p.manifest.id;
            meta.append(titleRow, sub);

            const actions = document.createElement("div");
            actions.className = "plugin-item-actions";
            const toggleBtn = document.createElement("button");
            toggleBtn.type = "button";
            toggleBtn.className = p.enabled ? "btn btn-secondary btn-sm" : "btn btn-primary btn-sm";
            toggleBtn.textContent = p.enabled ? "Откл." : "Вкл.";
            toggleBtn.addEventListener("click", async () => {
              const enabling = !p.enabled;
              if (enabling && p.requiresConsent && !p.consented) {
                const perms = Array.isArray(p.manifest.permissions)
                  ? p.manifest.permissions.join(", ")
                  : "";
                if (toggleBtn.dataset.confirmPending !== "1") {
                  toggleBtn.dataset.confirmPending = "1";
                  toggleBtn.textContent = "Подтвердить права";
                  setPlugStatus(
                    `Плагин «${p.manifest.name}» запрашивает повышенные права: ${perms}. Нажмите «Подтвердить права» ещё раз для включения.`
                  );
                  return;
                }
                delete toggleBtn.dataset.confirmPending;
              }
              try {
                const next = await invoke("set_plugin_enabled", {
                  pluginId: p.manifest.id,
                  enabled: enabling,
                  consentGranted: enabling && Boolean(p.requiresConsent),
                });
                renderPlugins(next);
              } catch (err) {
                setPlugStatus(String(err));
              }
            });
            const delBtn = document.createElement("button");
            delBtn.type = "button";
            delBtn.className = "btn btn-secondary btn-sm";
            delBtn.textContent = "Удалить";
            delBtn.addEventListener("click", async () => {
              try {
                const next = await invoke("remove_plugin", { pluginId: p.manifest.id });
                renderPlugins(next);
              } catch (err) {
                setPlugStatus(String(err));
              }
            });
            actions.append(toggleBtn, delBtn);
            row.append(meta, actions);
            listEl.appendChild(row);
          }
        }
      }
      if (regListEl) {
        regListEl.textContent = "";
        for (const url of snap.registries || []) {
          const row = document.createElement("div");
          row.className = "plugin-item";
          const meta = document.createElement("div");
          meta.className = "plugin-item-meta";
          const sub = document.createElement("div");
          sub.className = "plugin-item-sub mono";
          sub.textContent = url;
          meta.appendChild(sub);
          const actions = document.createElement("div");
          actions.className = "plugin-item-actions";
          const checkBtn = document.createElement("button");
          checkBtn.type = "button";
          checkBtn.className = "btn btn-secondary btn-sm";
          checkBtn.textContent = "Проверить";
          checkBtn.addEventListener("click", async () => {
            setPlugStatus(`Проверяем ${url}…`);
            try {
              const reg = await invoke("fetch_plugin_registry", { url });
              setPlugStatus(`Каталог «${reg.name}»: доступно пакетов — ${(reg.packages || []).length}`);
            } catch (err) {
              setPlugStatus(String(err));
            }
          });
          const rmBtn = document.createElement("button");
          rmBtn.type = "button";
          rmBtn.className = "btn btn-secondary btn-sm";
          rmBtn.textContent = "Удалить";
          rmBtn.addEventListener("click", async () => {
            try {
              renderPlugins(await invoke("remove_plugin_registry", { url }));
            } catch (err) {
              setPlugStatus(String(err));
            }
          });
          actions.append(checkBtn, rmBtn);
          row.append(meta, actions);
          regListEl.appendChild(row);
        }
      }
    };

    if (selEngine) {
      selEngine.addEventListener("change", async () => {
        if (!selectedGameId) return;
        try {
          uiSettings = await invoke("set_game_bridge_engine", {
            gameId: selectedGameId,
            engine: selEngine.value,
          });
        } catch (err) {
          showError(String(err));
        }
      });
    }
    if (installBtn && pkgInput) {
      installBtn.addEventListener("click", async () => {
        const p = pkgInput.value.trim();
        if (!p) return;
        try {
          renderPlugins(await invoke("install_plugin_package", { path: p }));
          pkgInput.value = "";
          setPlugStatus("Плагин установлен.");
        } catch (err) {
          setPlugStatus(String(err));
        }
      });
    }
    if (addRegBtn && regInput) {
      addRegBtn.addEventListener("click", async () => {
        const url = regInput.value.trim();
        if (!url) return;
        try {
          renderPlugins(await invoke("add_plugin_registry", { url }));
          regInput.value = "";
          setPlugStatus("Каталог добавлен.");
        } catch (err) {
          setPlugStatus(String(err));
        }
      });
    }

    invoke("get_plugins_state").then(renderPlugins).catch(() => {});
    if (gameSlotEl) {
      invoke("get_plugin_ui_slots", { slot: "game.actions", context: {} })
        .then((contribs) =>
          renderPluginUiNodes(gameSlotEl, contribs, (pluginId, actionId, values) =>
            invoke("invoke_plugin_action", { pluginId, actionId, values }).catch(() => {}),
          ),
        )
        .catch(() => {});
    }
  }

  window.addEventListener("DOMContentLoaded", init);
})();
