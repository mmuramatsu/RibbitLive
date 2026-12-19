import { existsSync, readFileSync, statSync } from 'node:fs';
import { createServer as createHttpServer, type IncomingMessage, type ServerResponse } from 'node:http';
import { createServer as createHttpsServer } from 'node:https';
import { extname, join, normalize, resolve } from 'node:path';
import { fileURLToPath } from 'node:url';
import { createDesktopReleaseResolver, handleDesktopReleaseRequest } from './desktopRelease.js';
import { createIceServerProvider } from './iceConfig.js';
import { createSignalingServer } from './signalingServer.js';

const PORT = Number(process.env.PORT ?? 3001);
const HOST = process.env.HOST ?? '0.0.0.0';
const TLS_KEY_PATH = process.env.TLS_KEY_PATH;
const TLS_CERT_PATH = process.env.TLS_CERT_PATH;

const MIME_TYPES: Record<string, string> = {
  '.html': 'text/html; charset=utf-8',
  '.js': 'application/javascript; charset=utf-8',
  '.css': 'text/css; charset=utf-8',
  '.json': 'application/json; charset=utf-8',
  '.svg': 'image/svg+xml',
  '.png': 'image/png',
  '.ico': 'image/x-icon',
  '.woff2': 'font/woff2',
};

const __dirname = fileURLToPath(new URL('.', import.meta.url));
const clientDistDir = resolve(__dirname, '../../client/dist');
const hasClientDist = existsSync(join(clientDistDir, 'index.html'));

const desktopReleaseResolver = createDesktopReleaseResolver(process.env);

function createRequestHandler(
  getHealth: () => { rooms: number; participants: number; turnEnabled: boolean },
) {
  const handleAsync = async (req: IncomingMessage, res: ServerResponse): Promise<void> => {
    const reqUrl = new URL(req.url ?? '/', `http://${req.headers.host ?? 'localhost'}`);

    if (reqUrl.pathname === '/health') {
      const stats = getHealth();
      res.writeHead(200, { 'Content-Type': 'application/json; charset=utf-8' });
      res.end(JSON.stringify({ status: 'ok', ...stats }));
      return;
    }

    if (await handleDesktopReleaseRequest(req, res, reqUrl.pathname, desktopReleaseResolver)) {
      return;
    }

    // Serve built client SPA if present (useful for standalone LAN HTTPS deployment).
    if (hasClientDist && req.method === 'GET') {
      const safePath = normalize(reqUrl.pathname).replace(/^(\.\.[/\\])+/, '');
      let filePath = join(clientDistDir, safePath === '/' ? 'index.html' : safePath);

      if (!filePath.startsWith(clientDistDir) || !existsSync(filePath) || statSync(filePath).isDirectory()) {
        filePath = join(clientDistDir, 'index.html');
      }

      const contentType = MIME_TYPES[extname(filePath)] ?? 'application/octet-stream';
      res.writeHead(200, { 'Content-Type': contentType });
      res.end(readFileSync(filePath));
      return;
    }

    res.writeHead(404, { 'Content-Type': 'application/json; charset=utf-8' });
    res.end(JSON.stringify({ error: 'Not found' }));
  };

  return (req: IncomingMessage, res: ServerResponse): void => {
    void handleAsync(req, res).catch((err) => {
      console.error('[Ribbit Live Signaling] Unexpected HTTP error:', err);
      if (!res.headersSent) {
        res.writeHead(500, { 'Content-Type': 'application/json; charset=utf-8' });
      }
      res.end(JSON.stringify({ error: 'Internal server error' }));
    });
  };
}

const iceProvider = createIceServerProvider(process.env);
let getStats = () => ({ rooms: 0, participants: 0, turnEnabled: iceProvider.turnEnabled });
const requestHandler = createRequestHandler(() => getStats());

const useTls = Boolean(TLS_KEY_PATH && TLS_CERT_PATH);
const server = useTls
  ? createHttpsServer(
      {
        key: readFileSync(TLS_KEY_PATH!),
        cert: readFileSync(TLS_CERT_PATH!),
      },
      requestHandler,
    )
  : createHttpServer(requestHandler);

const signaling = createSignalingServer({
  server,
  path: '/ws',
  getIceServers: (clientId) => iceProvider.getIceServers(clientId),
});
getStats = () => ({ ...signaling.roomManager.getStats(), turnEnabled: iceProvider.turnEnabled });

server.listen(PORT, HOST, () => {
  const proto = useTls ? 'https' : 'http';
  const wsProto = useTls ? 'wss' : 'ws';
  console.log(`[Ribbit Live Signaling] Listening on ${proto}://${HOST}:${PORT}`);
  console.log(`[Ribbit Live Signaling] WebSocket endpoint: ${wsProto}://${HOST}:${PORT}/ws`);
  if (iceProvider.turnEnabled) {
    console.log(
      `[Ribbit Live Signaling] TURN relay enabled (${iceProvider.turnMode}): ${iceProvider.turnUrls.join(', ')}`,
    );
  } else {
    console.log('[Ribbit Live Signaling] TURN relay not configured (STUN-only P2P)');
  }
  if (hasClientDist) {
    console.log(`[Ribbit Live Signaling] Serving static client from ${clientDistDir}`);
  }
});

async function shutdown(signal: string): Promise<void> {
  console.log(`\n[Ribbit Live Signaling] Received ${signal}, shutting down...`);
  await signaling.close();
  server.close(() => {
    process.exit(0);
  });
}

process.on('SIGINT', () => void shutdown('SIGINT'));
process.on('SIGTERM', () => void shutdown('SIGTERM'));
