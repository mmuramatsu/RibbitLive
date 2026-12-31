export type Locale = 'en' | 'pt-BR';

export interface Messages {
  documentTitle: string;
  common: {
    cancel: string;
    dismiss: string;
    refresh: string;
    refreshing: string;
    app: string;
    live: string;
    owner: string;
    audio: string;
    muted: string;
    noAudio: string;
    audioOn: string;
    videoOnly: string;
    videoAndAudio: string;
    standby: string;
    active: string;
    idle: string;
    viewer: (count: number) => string;
    connected: (count: number) => string;
    connectionState: Record<'idle' | 'connecting' | 'open' | 'closed' | 'error', string>;
  };
  languageToggle: {
    ariaLabel: string;
    switchToEn: string;
    switchToPtBr: string;
  };
  download: {
    label: string;
    windows: string;
    titleWithVersion: (version: string) => string;
    titleDefault: string;
  };
  lobby: {
    badge: string;
    subtitle: string;
    displayNameLabel: string;
    displayNamePlaceholder: string;
    roomIdLabel: string;
    roomIdPlaceholder: string;
    generate: string;
    signalingServerLabel: string;
    joining: string;
    joinNamedRoom: (roomId: string) => string;
    joinOrCreate: string;
    footnote: string;
    errorRoomId: string;
    errorDisplayName: string;
    errorSignalingUrl: string;
  };
  update: {
    regionLabel: string;
    available: (version: string) => string;
    current: (version: string) => string;
    failed: (detail: string) => string;
    installing: string;
    downloading: string;
    updateAndRestart: string;
    later: string;
  };
  mainStage: {
    ariaLabel: string;
    noStreamSelected: string;
    emptyPrefix: string;
    emptyAction: string;
    emptySuffix: string;
    broadcasting: (mediaSummary: string, viewerCount: number) => string;
    watching: (name: string) => string;
    autoplayMuted: string;
    establishingConnection: (name: string) => string;
    unmuteAudio: string;
    muteAudio: string;
    volume: string;
    noAudioTooltip: string;
    statsTooltip: string;
    audioBitrate: (kbps: number) => string;
    connecting: string;
    exitFullscreen: string;
    fullscreen: string;
    stopWatching: string;
  };
  moderation: {
    menuLabel: (name: string) => string;
    manageTooltip: (name: string) => string;
    kick: string;
    kickTooltip: (name: string) => string;
    ban: string;
    banTooltip: (name: string) => string;
    kickedNotice: (roomId: string) => string;
    bannedNotice: (roomId: string) => string;
  };
  roomView: {
    dismissError: string;
  };
  sidebar: {
    ariaLabel: string;
    signalingTooltip: (state: string) => string;
    leaveTitle: string;
    leave: string;
    inviteCopied: string;
    copyInvite: string;
    copyInvitePrompt: string;
    shareScreen: string;
    qualityPreset: string;
    maxBitrate: string;
    captureTarget: string;
    legacyToggleLabel: string;
    legacyToggleTooltip: string;
    changeScreenTitle: string;
    changeScreen: string;
    stopSharing: string;
    nativeLive: string;
    broadcasting: string;
    audioPillLabel: (label: string) => string;
    audioActiveTooltip: string;
    audioSource: string;
    refreshAppsTitle: string;
    audioAuto: string;
    audioAll: string;
    audioOff: string;
    audioAppPid: (pid: number) => string;
    audioAppsGroup: string;
    nativeStatsTooltip: string;
    sourceLabel: string;
    capturing: string;
    pausedHidden: string;
    hwTiers: (count: number) => string;
    gpuLimitWarning: (swCount: number, totalCount: number) => string;
    cpuLimitWarning: (encoder: string) => string;
    changeSource: string;
    meshWarning: (maxViewers: number) => string;
    participants: string;
    youTag: string;
    roomOwnerTitle: string;
    watching: string;
    watch: string;
    banned: string;
    unbanTitle: (name: string) => string;
    unban: string;
    noAudioHint: {
      desktop: string;
      firefox: string;
      window: string;
      monitor: string;
      browser: string;
      default: string;
    };
  };
  sourcePicker: {
    titleStart: string;
    titleChange: string;
    closePicker: string;
    tabApplications: string;
    tabScreens: string;
    scanning: string;
    emptyWindows: string;
    emptyMonitors: string;
    minimizedWindow: string;
    primaryDisplay: string;
    display: string;
    resolutionAndFps: string;
    maxBitrate: string;
    codec: string;
    codecAuto: string;
    codecVp8: string;
    codecVp9: string;
    codecH264: string;
    audioSource: string;
    audioAppsGroup: string;
    autoAudioWindow: (appName: string) => string;
    autoAudioSystem: string;
    switching: string;
    starting: string;
    switchScreen: string;
    goLive: string;
    listFailed: string;
    startFailed: string;
  };
  presets: Record<'1080p30' | '1080p60' | 'native30' | 'native60', string>;
  bitrates: Record<3000 | 6000 | 10000 | 15000, string>;
  audioLabels: {
    appOnly: (label: string) => string;
    systemNoEcho: string;
    systemAudio: string;
  };
  errors: {
    signalingConnection: string;
    closedBeforeJoin: string;
    serverCodes: {
      INVALID_JOIN: string;
      NOT_IN_ROOM: string;
      WATCH_REJECTED: string;
      PEER_NOT_IN_ROOM: string;
      KICK_REJECTED: string;
      BAN_REJECTED: string;
      UNBAN_REJECTED: string;
      INVALID_MESSAGE: string;
    };
    nativeStartFallback: (detail: string) => string;
    nativeStartFailed: (detail: string) => string;
    nativeSwitchFailed: (detail: string) => string;
    captureScreenFailed: (name: string, message: string) => string;
    failedToStartCapture: string;
    surroundingAudioFallback: string;
    noVideoTrack: string;
    captureUnavailable: string;
    nativeAudioFailed: (detail: string) => string;
    switchNativeAudioFailed: (detail: string) => string;
    switchAudioFailed: (detail: string) => string;
    enableAudioFailed: (detail: string) => string;
    connectViewerFailed: string;
    createOfferFailed: string;
    applyAnswerFailed: string;
    peerConnectionFailed: string;
    negotiateAnswerFailed: string;
  };
}

export const en: Messages = {
  documentTitle: 'Ribbit Live — P2P Screen Sharing',
  common: {
    cancel: 'Cancel',
    dismiss: 'Dismiss',
    refresh: 'Refresh',
    refreshing: 'Refreshing...',
    app: 'App',
    live: 'LIVE',
    owner: 'OWNER',
    audio: 'Audio',
    muted: 'Muted',
    noAudio: 'No Audio',
    audioOn: 'Audio ON',
    videoOnly: 'video only',
    videoAndAudio: 'video + audio',
    standby: 'Standby',
    active: 'ACTIVE',
    idle: 'Idle',
    viewer: (count) => (count === 1 ? 'viewer' : 'viewers'),
    connected: () => 'connected',
    connectionState: {
      idle: 'idle',
      connecting: 'connecting',
      open: 'open',
      closed: 'closed',
      error: 'error',
    },
  },
  languageToggle: {
    ariaLabel: 'Change language',
    switchToEn: 'Switch language to English',
    switchToPtBr: 'Mudar idioma para Português (BR)',
  },
  download: {
    label: 'Download Desktop',
    windows: 'Windows',
    titleWithVersion: (version) => `Download Ribbit Live ${version} for Windows (.exe)`,
    titleDefault: 'Download Ribbit Live for Windows (.exe)',
  },
  lobby: {
    badge: 'P2P Screen Share',
    subtitle: 'Direct screen sharing app. No servers, no bloat, just Ribbit.',
    displayNameLabel: 'Display Name',
    displayNamePlaceholder: 'e.g. Alex',
    roomIdLabel: 'Room ID',
    roomIdPlaceholder: 'e.g. design-review',
    generate: 'Generate',
    signalingServerLabel: 'Signaling Server',
    joining: 'Joining Room...',
    joinNamedRoom: (roomId) => `Join Room "${roomId}"`,
    joinOrCreate: 'Join or Create Room',
    footnote:
      'No accounts, no recordings, zero idle media bandwidth. Optimal for 1 broadcaster and up to 3–4 concurrent viewers.',
    errorRoomId: 'Please enter a Room ID (letters, numbers, hyphens, or underscores).',
    errorDisplayName: 'Please enter a display name.',
    errorSignalingUrl: 'Signaling server URL must start with ws:// or wss://',
  },
  update: {
    regionLabel: 'Application update available',
    available: (version) => `Update available · v${version}`,
    current: (version) => ` (current v${version})`,
    failed: (detail) => `Update failed: ${detail}`,
    installing: 'Installing update & restarting...',
    downloading: 'Downloading update...',
    updateAndRestart: 'Update & Restart',
    later: 'Later',
  },
  mainStage: {
    ariaLabel: 'Main Stage',
    noStreamSelected: 'No Stream Selected',
    emptyPrefix: 'Select a sharing user from the sidebar to watch, or click ',
    emptyAction: 'Share Screen',
    emptySuffix: ' to broadcast.',
    broadcasting: (mediaSummary, viewerCount) =>
      `You are broadcasting (${mediaSummary}) · ${viewerCount} ${viewerCount === 1 ? 'viewer' : 'viewers'} connected`,
    watching: (name) => `Watching ${name}`,
    autoplayMuted: 'Audio muted by browser — Click to unmute',
    establishingConnection: (name) => `Establishing P2P connection to ${name}...`,
    unmuteAudio: 'Unmute audio',
    muteAudio: 'Mute audio',
    volume: 'Volume',
    noAudioTooltip: 'No audio track is being transmitted by the broadcaster',
    statsTooltip: 'WebRTC live stream statistics',
    audioBitrate: (kbps) => ` · Audio ${kbps} kbps`,
    connecting: 'Connecting...',
    exitFullscreen: 'Exit Fullscreen',
    fullscreen: 'Fullscreen',
    stopWatching: 'Stop Watching',
  },
  moderation: {
    menuLabel: (name) => `Moderation actions for ${name}`,
    manageTooltip: (name) => `Manage ${name}`,
    kick: 'Kick',
    kickTooltip: (name) => `Kick ${name} from the room`,
    ban: 'Ban',
    banTooltip: (name) => `Ban ${name} from rejoining this room`,
    kickedNotice: (roomId) => `You were kicked from room "${roomId}" by the room owner.`,
    bannedNotice: (roomId) => `You are banned from room "${roomId}".`,
  },
  roomView: {
    dismissError: 'Dismiss error',
  },
  sidebar: {
    ariaLabel: 'Room Sidebar',
    signalingTooltip: (state) => `Signaling: ${state}`,
    leaveTitle: 'Leave room',
    leave: 'Leave',
    inviteCopied: 'Invite Link Copied!',
    copyInvite: 'Copy Invite Link',
    copyInvitePrompt: 'Copy room invite link:',
    shareScreen: 'Share Screen',
    qualityPreset: 'Quality Preset',
    maxBitrate: 'Max Bitrate',
    captureTarget: 'Capture Target',
    legacyToggleLabel: 'Use browser capture (legacy)',
    legacyToggleTooltip:
      'Switch between native borderless Windows capture (no popup) and WebView2 getDisplayMedia()',
    changeScreenTitle: 'Switch screen or window without disconnecting viewers',
    changeScreen: 'Change Screen',
    stopSharing: 'Stop Sharing',
    nativeLive: 'Native Live',
    broadcasting: 'Broadcasting',
    audioPillLabel: (label) => `Audio: ${label}`,
    audioActiveTooltip: 'Audio active',
    audioSource: 'Audio Source',
    refreshAppsTitle: 'Refresh running apps',
    audioAuto: 'Auto (shared window only, else all)',
    audioAll: 'All system audio (except Ribbit Live)',
    audioOff: 'Off (video only)',
    audioAppPid: (pid) => `App (PID ${pid})`,
    audioAppsGroup: 'Specific App Only (excludes Discord / other)',
    nativeStatsTooltip: 'Native Rust capture & WebRTC encoder stats',
    sourceLabel: 'Source:',
    capturing: 'Capturing',
    pausedHidden: ' · Paused (hidden)',
    hwTiers: (count) => ` (HW · ${count} tiers)`,
    gpuLimitWarning: (swCount, totalCount) =>
      `GPU encode session limit reached: ${swCount} of ${totalCount} viewers fell back to software encoding. Lowering FPS or resolution reduces CPU usage.`,
    cpuLimitWarning: (encoder) =>
      `CPU-limited software encoding (${encoder || 'SW'}). Consider switching to 30 fps or 1080p.`,
    changeSource: 'Change Source',
    meshWarning: (maxViewers) =>
      `P2P mesh uploads separately per viewer; >${maxViewers} viewers may saturate upload bandwidth.`,
    participants: 'Participants',
    youTag: ' (You)',
    roomOwnerTitle: 'Room Owner',
    watching: 'Watching',
    watch: 'Watch',
    banned: 'Banned',
    unbanTitle: (name) => `Unban ${name}`,
    unban: 'Unban',
    noAudioHint: {
      desktop:
        'Audio sharing is off (or unavailable). Pick an app or "Auto" under Audio Source to enable audio live without disconnecting viewers.',
      firefox:
        'Firefox does not support system or tab audio capture in getDisplayMedia() on Windows. Use Chrome or Edge to share audio.',
      window:
        'You shared an application window without audio. Most browsers cannot capture audio from an individual window (or default system audio OFF). To include VLC/app audio, click Change Source, choose "Entire Screen", and toggle "Also share system audio" ON.',
      monitor:
        'You shared Entire Screen without audio. Click Change Source, pick your screen, and turn ON the "Also share system audio" switch at the bottom of the browser prompt.',
      browser:
        'You shared a browser tab without audio. Click Change Source and ensure "Also share tab audio" is toggled ON in the browser prompt.',
      default:
        'No audio track was captured by the browser. Click Change Source and toggle "Also share tab/system audio" ON (or use Entire Screen / Browser Tab).',
    },
  },
  sourcePicker: {
    titleStart: 'Share Your Screen',
    titleChange: 'Switch Screen or Window',
    closePicker: 'Close picker',
    tabApplications: 'Applications',
    tabScreens: 'Screens',
    scanning: 'Scanning monitors and open windows...',
    emptyWindows: 'No capturable application windows detected. Open an app and click Refresh.',
    emptyMonitors: 'No monitors detected.',
    minimizedWindow: 'Minimized Window',
    primaryDisplay: 'Primary display',
    display: 'Display',
    resolutionAndFps: 'Resolution & FPS',
    maxBitrate: 'Max Bitrate',
    codec: 'Codec',
    codecAuto: 'Auto (VP9 30fps / VP8 60fps)',
    codecVp8: 'VP8 (Fastest / 60fps)',
    codecVp9: 'VP9 (Sharpest text)',
    codecH264: 'H.264',
    audioSource: 'Audio Source',
    audioAppsGroup: 'Specific App Only',
    autoAudioWindow: (appName) => `Auto audio: isolates ${appName} only`,
    autoAudioSystem: 'Auto audio: captures all system audio except Ribbit Live',
    switching: 'Switching...',
    starting: 'Starting...',
    switchScreen: 'Switch Screen',
    goLive: 'Go Live',
    listFailed: 'Failed to list screens and windows.',
    startFailed: 'Failed to start screen capture.',
  },
  presets: {
    '1080p30': '1080p · 30 fps (Sharp / Default)',
    '1080p60': '1080p · 60 fps (High Motion)',
    native30: 'Native Resolution · 30 fps',
    native60: 'Native Resolution · 60 fps',
  },
  bitrates: {
    3000: '3 Mbps (Low bandwidth)',
    6000: '6 Mbps (Balanced / Default)',
    10000: '10 Mbps (High quality)',
    15000: '15 Mbps (Ultra / LAN)',
  },
  audioLabels: {
    appOnly: (label) => `${label} (app only)`,
    systemNoEcho: 'System (no echo)',
    systemAudio: 'System audio',
  },
  errors: {
    signalingConnection: 'Signaling connection error. Ensure the signaling server is running.',
    closedBeforeJoin: 'Connection closed before joining the room.',
    serverCodes: {
      INVALID_JOIN: 'Valid Room ID and display name are required.',
      NOT_IN_ROOM: 'Join a room before updating share status.',
      WATCH_REJECTED: 'Cannot watch target broadcaster.',
      PEER_NOT_IN_ROOM: 'Target peer is not in your room.',
      KICK_REJECTED: 'Could not kick user.',
      BAN_REJECTED: 'Could not ban user.',
      UNBAN_REJECTED: 'Could not unban user.',
      INVALID_MESSAGE: 'Malformed signaling message.',
    },
    nativeStartFallback: (detail) =>
      `Native capture failed (${detail}). Falling back to browser capture...`,
    nativeStartFailed: (detail) => `Could not start native screen capture: ${detail}`,
    nativeSwitchFailed: (detail) => `Could not switch screen source: ${detail}`,
    captureScreenFailed: (name, message) => `Could not capture screen (${name}): ${message}`,
    failedToStartCapture: 'Failed to start screen capture.',
    surroundingAudioFallback:
      'Sharing video without audio: the browser could not start the system audio source. ' +
      'Your default Windows playback device is likely set to 5.1/7.1 surround, which ' +
      'Chromium cannot loopback-capture. Set it to 2-channel Stereo (Sound settings / ' +
      'mmsys.cpl > Configure, or disable 7.1 Surround in Logitech G HUB), or share a ' +
      'browser tab with "Share tab audio" instead.',
    noVideoTrack: 'No video track was returned by the display capture picker.',
    captureUnavailable:
      'Screen capture is unavailable. Modern browsers require HTTPS (or http://localhost) for getDisplayMedia().',
    nativeAudioFailed: (detail) =>
      `Sharing video without audio: native audio capture failed (${detail}).`,
    switchNativeAudioFailed: (detail) =>
      `Switched video without audio: native audio failed (${detail}).`,
    switchAudioFailed: (detail) => `Could not switch audio source: ${detail}`,
    enableAudioFailed: (detail) => `Could not enable audio source: ${detail}`,
    connectViewerFailed: 'Failed to connect viewer.',
    createOfferFailed: 'Failed to create WebRTC offer.',
    applyAnswerFailed: 'Failed to apply SDP answer.',
    peerConnectionFailed: 'Peer connection failed. Try watching the stream again.',
    negotiateAnswerFailed: 'Failed to negotiate WebRTC answer.',
  },
};

export const ptBR: Messages = {
  documentTitle: 'Ribbit Live — Compartilhamento de Tela P2P',
  common: {
    cancel: 'Cancelar',
    dismiss: 'Fechar',
    refresh: 'Atualizar',
    refreshing: 'Atualizando...',
    app: 'App',
    live: 'AO VIVO',
    owner: 'DONO',
    audio: 'Áudio',
    muted: 'Silenciado',
    noAudio: 'Sem áudio',
    audioOn: 'Áudio ligado',
    videoOnly: 'apenas vídeo',
    videoAndAudio: 'vídeo + áudio',
    standby: 'Standby',
    active: 'ATIVA',
    idle: 'Inativo',
    viewer: (count) => (count === 1 ? 'espectador' : 'espectadores'),
    connected: (count) => (count === 1 ? 'conectado' : 'conectados'),
    connectionState: {
      idle: 'ocioso',
      connecting: 'conectando',
      open: 'aberto',
      closed: 'fechado',
      error: 'erro',
    },
  },
  languageToggle: {
    ariaLabel: 'Mudar idioma',
    switchToEn: 'Switch language to English',
    switchToPtBr: 'Mudar idioma para Português (BR)',
  },
  download: {
    label: 'Baixar Desktop',
    windows: 'Windows',
    titleWithVersion: (version) => `Baixar Ribbit Live ${version} para Windows (.exe)`,
    titleDefault: 'Baixar Ribbit Live para Windows (.exe)',
  },
  lobby: {
    badge: 'Tela P2P',
    subtitle: 'App de compartilhamento de tela direto. Sem servidores, sem excessos, apenas Ribbit.',
    displayNameLabel: 'Nome de exibição',
    displayNamePlaceholder: 'ex.: Alex',
    roomIdLabel: 'ID da sala',
    roomIdPlaceholder: 'ex.: revisao-design',
    generate: 'Gerar',
    signalingServerLabel: 'Servidor de sinalização',
    joining: 'Entrando na sala...',
    joinNamedRoom: (roomId) => `Entrar na sala "${roomId}"`,
    joinOrCreate: 'Entrar ou criar sala',
    footnote:
      'Sem contas, sem gravações, zero uso de banda ocioso. Ideal para 1 transmissor e até 3–4 espectadores simultâneos.',
    errorRoomId: 'Informe um ID da sala (letras, números, hífens ou sublinhados).',
    errorDisplayName: 'Informe um nome de exibição.',
    errorSignalingUrl: 'A URL do servidor de sinalização deve começar com ws:// ou wss://',
  },
  update: {
    regionLabel: 'Atualização do aplicativo disponível',
    available: (version) => `Atualização disponível · v${version}`,
    current: (version) => ` (atual v${version})`,
    failed: (detail) => `Falha na atualização: ${detail}`,
    installing: 'Instalando atualização e reiniciando...',
    downloading: 'Baixando atualização...',
    updateAndRestart: 'Atualizar e reiniciar',
    later: 'Depois',
  },
  mainStage: {
    ariaLabel: 'Palco principal',
    noStreamSelected: 'Nenhuma transmissão selecionada',
    emptyPrefix: 'Selecione um usuário compartilhando na barra lateral para assistir, ou clique em ',
    emptyAction: 'Compartilhar tela',
    emptySuffix: ' para transmitir.',
    broadcasting: (mediaSummary, viewerCount) =>
      `Você está transmitindo (${mediaSummary}) · ${viewerCount} ${viewerCount === 1 ? 'espectador conectado' : 'espectadores conectados'}`,
    watching: (name) => `Assistindo ${name}`,
    autoplayMuted: 'Áudio silenciado pelo navegador — Clique para ativar',
    establishingConnection: (name) => `Estabelecendo conexão P2P com ${name}...`,
    unmuteAudio: 'Ativar áudio',
    muteAudio: 'Silenciar áudio',
    volume: 'Volume',
    noAudioTooltip: 'Nenhuma faixa de áudio está sendo transmitida',
    statsTooltip: 'Estatísticas da transmissão WebRTC ao vivo',
    audioBitrate: (kbps) => ` · Áudio ${kbps} kbps`,
    connecting: 'Conectando...',
    exitFullscreen: 'Sair da tela cheia',
    fullscreen: 'Tela cheia',
    stopWatching: 'Parar de assistir',
  },
  moderation: {
    menuLabel: (name) => `Ações de moderação para ${name}`,
    manageTooltip: (name) => `Gerenciar ${name}`,
    kick: 'Expulsar',
    kickTooltip: (name) => `Expulsar ${name} da sala`,
    ban: 'Banir',
    banTooltip: (name) => `Banir ${name} de entrar novamente nesta sala`,
    kickedNotice: (roomId) => `Você foi expulso da sala "${roomId}" pelo dono da sala.`,
    bannedNotice: (roomId) => `Você foi banido da sala "${roomId}".`,
  },
  roomView: {
    dismissError: 'Fechar erro',
  },
  sidebar: {
    ariaLabel: 'Barra lateral da sala',
    signalingTooltip: (state) => `Sinalização: ${state}`,
    leaveTitle: 'Sair da sala',
    leave: 'Sair',
    inviteCopied: 'Link de convite copiado!',
    copyInvite: 'Copiar link de convite',
    copyInvitePrompt: 'Copie o link de convite da sala:',
    shareScreen: 'Compartilhar tela',
    qualityPreset: 'Qualidade',
    maxBitrate: 'Bitrate máx.',
    captureTarget: 'Alvo de captura',
    legacyToggleLabel: 'Usar captura do navegador (legado)',
    legacyToggleTooltip:
      'Alterna entre captura nativa sem bordas do Windows (sem popup) e WebView2 getDisplayMedia()',
    changeScreenTitle: 'Trocar tela ou janela sem desconectar espectadores',
    changeScreen: 'Trocar tela',
    stopSharing: 'Parar de compartilhar',
    nativeLive: 'Nativo ao vivo',
    broadcasting: 'Transmitindo',
    audioPillLabel: (label) => `Áudio: ${label}`,
    audioActiveTooltip: 'Áudio ativo',
    audioSource: 'Fonte de áudio',
    refreshAppsTitle: 'Atualizar apps em execução',
    audioAuto: 'Auto (só janela compartilhada, senão tudo)',
    audioAll: 'Todo o áudio do sistema (exceto Ribbit Live)',
    audioOff: 'Desligado (apenas vídeo)',
    audioAppPid: (pid) => `App (PID ${pid})`,
    audioAppsGroup: 'Somente app específico (exclui Discord / outros)',
    nativeStatsTooltip: 'Estatísticas da captura nativa Rust e do encoder WebRTC',
    sourceLabel: 'Fonte:',
    capturing: 'Capturando',
    pausedHidden: ' · Pausado (oculto)',
    hwTiers: (count) => ` (HW · ${count} camadas)`,
    gpuLimitWarning: (swCount, totalCount) =>
      `Limite de sessões de encoding da GPU atingido: ${swCount} de ${totalCount} espectadores passaram para encoding por software. Reduzir FPS ou resolução diminui o uso de CPU.`,
    cpuLimitWarning: (encoder) =>
      `Encoding por software limitado pela CPU (${encoder || 'SW'}). Considere mudar para 30 fps ou 1080p.`,
    changeSource: 'Trocar fonte',
    meshWarning: (maxViewers) =>
      `O mesh P2P faz upload separado por espectador; mais de ${maxViewers} espectadores podem saturar a banda de upload.`,
    participants: 'Participantes',
    youTag: ' (Você)',
    roomOwnerTitle: 'Dono da sala',
    watching: 'Assistindo',
    watch: 'Assistir',
    banned: 'Banidos',
    unbanTitle: (name) => `Desbanir ${name}`,
    unban: 'Desbanir',
    noAudioHint: {
      desktop:
        'O compartilhamento de áudio está desligado (ou indisponível). Escolha um app ou "Auto" em Fonte de áudio para ativar o áudio ao vivo sem desconectar espectadores.',
      firefox:
        'O Firefox não suporta captura de áudio do sistema ou de aba no getDisplayMedia() no Windows. Use Chrome ou Edge para compartilhar áudio.',
      window:
        'Você compartilhou uma janela de aplicativo sem áudio. A maioria dos navegadores não captura áudio de uma janela individual (ou deixa o áudio do sistema desligado por padrão). Para incluir áudio do VLC/app, clique em Trocar fonte, escolha "Tela inteira" e ative "Também compartilhar áudio do sistema".',
      monitor:
        'Você compartilhou a Tela inteira sem áudio. Clique em Trocar fonte, escolha sua tela e ative a opção "Também compartilhar áudio do sistema" na parte inferior da janela do navegador.',
      browser:
        'Você compartilhou uma aba do navegador sem áudio. Clique em Trocar fonte e verifique se "Também compartilhar áudio da aba" está ativado na janela do navegador.',
      default:
        'Nenhuma faixa de áudio foi capturada pelo navegador. Clique em Trocar fonte e ative "Também compartilhar áudio da aba/sistema" (ou use Tela inteira / Aba do navegador).',
    },
  },
  sourcePicker: {
    titleStart: 'Compartilhar sua tela',
    titleChange: 'Trocar tela ou janela',
    closePicker: 'Fechar seletor',
    tabApplications: 'Aplicativos',
    tabScreens: 'Telas',
    scanning: 'Buscando monitores e janelas abertas...',
    emptyWindows: 'Nenhuma janela capturável detectada. Abra um app e clique em Atualizar.',
    emptyMonitors: 'Nenhum monitor detectado.',
    minimizedWindow: 'Janela minimizada',
    primaryDisplay: 'Monitor principal',
    display: 'Monitor',
    resolutionAndFps: 'Resolução e FPS',
    maxBitrate: 'Bitrate máx.',
    codec: 'Codec',
    codecAuto: 'Auto (VP9 30fps / VP8 60fps)',
    codecVp8: 'VP8 (Mais rápido / 60fps)',
    codecVp9: 'VP9 (Texto mais nítido)',
    codecH264: 'H.264',
    audioSource: 'Fonte de áudio',
    audioAppsGroup: 'Somente app específico',
    autoAudioWindow: (appName) => `Áudio auto: isola somente ${appName}`,
    autoAudioSystem: 'Áudio auto: captura todo o áudio do sistema exceto Ribbit Live',
    switching: 'Trocando...',
    starting: 'Iniciando...',
    switchScreen: 'Trocar tela',
    goLive: 'Transmitir',
    listFailed: 'Falha ao listar telas e janelas.',
    startFailed: 'Falha ao iniciar captura de tela.',
  },
  presets: {
    '1080p30': '1080p · 30 fps (Nítido / Padrão)',
    '1080p60': '1080p · 60 fps (Mais fluido)',
    native30: 'Resolução nativa · 30 fps',
    native60: 'Resolução nativa · 60 fps',
  },
  bitrates: {
    3000: '3 Mbps (Baixa banda)',
    6000: '6 Mbps (Equilibrado / Padrão)',
    10000: '10 Mbps (Alta qualidade)',
    15000: '15 Mbps (Ultra / LAN)',
  },
  audioLabels: {
    appOnly: (label) => `${label} (só o app)`,
    systemNoEcho: 'Sistema (sem eco)',
    systemAudio: 'Áudio do sistema',
  },
  errors: {
    signalingConnection: 'Erro na conexão de sinalização. Verifique se o servidor está rodando.',
    closedBeforeJoin: 'Conexão encerrada antes de entrar na sala.',
    serverCodes: {
      INVALID_JOIN: 'Informe um ID da sala e um nome de exibição válidos.',
      NOT_IN_ROOM: 'Entre em uma sala antes de atualizar o status de compartilhamento.',
      WATCH_REJECTED: 'Não foi possível assistir a esta transmissão.',
      PEER_NOT_IN_ROOM: 'O participante não está na sua sala.',
      KICK_REJECTED: 'Não foi possível expulsar o usuário.',
      BAN_REJECTED: 'Não foi possível banir o usuário.',
      UNBAN_REJECTED: 'Não foi possível desbanir o usuário.',
      INVALID_MESSAGE: 'Mensagem de sinalização inválida.',
    },
    nativeStartFallback: (detail) =>
      `A captura nativa falhou (${detail}). Alternando para captura do navegador...`,
    nativeStartFailed: (detail) => `Não foi possível iniciar a captura nativa: ${detail}`,
    nativeSwitchFailed: (detail) => `Não foi possível trocar a fonte de tela: ${detail}`,
    captureScreenFailed: (name, message) => `Não foi possível capturar a tela (${name}): ${message}`,
    failedToStartCapture: 'Falha ao iniciar a captura de tela.',
    surroundingAudioFallback:
      'Compartilhando vídeo sem áudio: o navegador não conseguiu iniciar a fonte de áudio do sistema. ' +
      'Seu dispositivo de saída padrão do Windows provavelmente está em surround 5.1/7.1, o que o ' +
      'Chromium não consegue capturar via loopback. Defina para Estéreo 2 canais (Configurações de som / ' +
      'mmsys.cpl > Configurar, ou desative o Surround 7.1 no Logitech G HUB), ou compartilhe uma ' +
      'aba do navegador com "Compartilhar áudio da aba".',
    noVideoTrack: 'Nenhuma faixa de vídeo foi retornada pelo seletor de captura.',
    captureUnavailable:
      'Captura de tela indisponível. Navegadores modernos exigem HTTPS (ou http://localhost) para getDisplayMedia().',
    nativeAudioFailed: (detail) =>
      `Compartilhando vídeo sem áudio: falha na captura de áudio nativo (${detail}).`,
    switchNativeAudioFailed: (detail) =>
      `Vídeo trocado sem áudio: falha no áudio nativo (${detail}).`,
    switchAudioFailed: (detail) => `Não foi possível trocar a fonte de áudio: ${detail}`,
    enableAudioFailed: (detail) => `Não foi possível ativar a fonte de áudio: ${detail}`,
    connectViewerFailed: 'Falha ao conectar espectador.',
    createOfferFailed: 'Falha ao criar oferta WebRTC.',
    applyAnswerFailed: 'Falha ao aplicar resposta SDP.',
    peerConnectionFailed: 'Falha na conexão peer-to-peer. Tente assistir novamente.',
    negotiateAnswerFailed: 'Falha ao negociar resposta WebRTC.',
  },
};

export const MESSAGES: Record<Locale, Messages> = {
  en,
  'pt-BR': ptBR,
};
