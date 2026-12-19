import assert from 'node:assert/strict';
import { createServer } from 'node:http';
import type { AddressInfo } from 'node:net';
import { describe, it } from 'node:test';
import {
  createDesktopReleaseResolver,
  extractWindowsInstallerUrl,
  handleDesktopReleaseRequest,
} from '../desktopRelease.js';

describe('extractWindowsInstallerUrl', () => {
  it('prefers the NSIS .exe installer when both NSIS and MSI targets are present', () => {
    const manifest = {
      version: '0.1.2',
      platforms: {
        'windows-x86_64': {
          url: 'https://github.com/mmuramatsu/RibbitLive/releases/download/v0.1.2/Ribbit.Live_0.1.2_x64_en-US.msi',
        },
        'windows-x86_64-msi': {
          url: 'https://github.com/mmuramatsu/RibbitLive/releases/download/v0.1.2/Ribbit.Live_0.1.2_x64_en-US.msi',
        },
        'windows-x86_64-nsis': {
          url: 'https://github.com/mmuramatsu/RibbitLive/releases/download/v0.1.2/Ribbit.Live_0.1.2_x64-setup.exe',
        },
      },
    };

    const result = extractWindowsInstallerUrl(manifest);
    assert.deepEqual(result, {
      version: '0.1.2',
      url: 'https://github.com/mmuramatsu/RibbitLive/releases/download/v0.1.2/Ribbit.Live_0.1.2_x64-setup.exe',
    });
  });

  it('uses windows-x86_64 .exe when explicit -nsis key is absent and strips leading v', () => {
    const manifest = {
      version: 'v0.2.0',
      platforms: {
        'windows-x86_64': {
          url: 'https://github.com/mmuramatsu/RibbitLive/releases/download/v0.2.0/Ribbit.Live_0.2.0_x64-setup.exe',
        },
      },
    };

    const result = extractWindowsInstallerUrl(manifest);
    assert.deepEqual(result, {
      version: '0.2.0',
      url: 'https://github.com/mmuramatsu/RibbitLive/releases/download/v0.2.0/Ribbit.Live_0.2.0_x64-setup.exe',
    });
  });

  it('falls back to MSI when no .exe is available', () => {
    const manifest = {
      version: '0.1.1',
      platforms: {
        'windows-x86_64-msi': {
          url: 'https://github.com/mmuramatsu/RibbitLive/releases/download/v0.1.1/Ribbit.Live_0.1.1_x64_en-US.msi',
        },
      },
    };

    const result = extractWindowsInstallerUrl(manifest);
    assert.deepEqual(result, {
      version: '0.1.1',
      url: 'https://github.com/mmuramatsu/RibbitLive/releases/download/v0.1.1/Ribbit.Live_0.1.1_x64_en-US.msi',
    });
  });

  it('rejects unsafe or non-HTTPS URLs by default', () => {
    const unsafeManifest = {
      version: '0.1.1',
      platforms: {
        'windows-x86_64-nsis': {
          url: 'javascript:alert(1)',
        },
        'windows-x86_64': {
          url: 'http://example.com/setup.exe',
        },
      },
    };

    assert.equal(extractWindowsInstallerUrl(unsafeManifest), null);
  });

  it('returns null when manifest has no Windows platforms', () => {
    const manifest = {
      version: '0.1.1',
      platforms: {
        'darwin-aarch64': {
          url: 'https://example.com/app.tar.gz',
        },
      },
    };
    assert.equal(extractWindowsInstallerUrl(manifest), null);
  });
});

describe('createDesktopReleaseResolver', () => {
  it('caches resolved manifest, deduplicates concurrent calls, and refreshes after TTL', async () => {
    let clock = 1_000_000;
    let fetchCalls = 0;
    let currentVersion = '0.1.1';

    const mockFetch: typeof fetch = async () => {
      fetchCalls += 1;
      const version = currentVersion;
      return new Response(
        JSON.stringify({
          version,
          platforms: {
            'windows-x86_64-nsis': {
              url: `https://github.com/mmuramatsu/RibbitLive/releases/download/v${version}/Ribbit.Live_${version}_x64-setup.exe`,
            },
          },
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      );
    };

    const resolver = createDesktopReleaseResolver(
      {},
      {
        cacheTtlMs: 60_000,
        fetchImpl: mockFetch,
        now: () => clock,
      },
    );

    // Concurrent calls should share a single fetch
    const [r1, r2] = await Promise.all([
      resolver.resolveWindowsDownload(),
      resolver.resolveWindowsDownload(),
    ]);
    assert.equal(fetchCalls, 1);
    assert.equal(r1.resolved, true);
    assert.equal(r1.version, '0.1.1');
    assert.deepEqual(r1, r2);

    // Cached within TTL
    clock += 30_000;
    const r3 = await resolver.resolveWindowsDownload();
    assert.equal(fetchCalls, 1);
    assert.equal(r3.version, '0.1.1');

    // Refreshes after TTL expires
    currentVersion = '0.2.0';
    clock += 35_000;
    const r4 = await resolver.resolveWindowsDownload();
    assert.equal(fetchCalls, 2);
    assert.equal(r4.version, '0.2.0');
    assert.match(r4.redirectUrl, /Ribbit\.Live_0\.2\.0_x64-setup\.exe$/);
  });

  it('falls back to releases page on failure and recovers after failureCacheTtlMs', async () => {
    let clock = 2_000_000;
    let shouldFail = true;
    let fetchCalls = 0;

    const mockFetch: typeof fetch = async () => {
      fetchCalls += 1;
      if (shouldFail) {
        return new Response('Not Found', { status: 404 });
      }
      return new Response(
        JSON.stringify({
          version: '0.1.3',
          platforms: {
            'windows-x86_64-nsis': {
              url: 'https://github.com/mmuramatsu/RibbitLive/releases/download/v0.1.3/Ribbit.Live_0.1.3_x64-setup.exe',
            },
          },
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      );
    };

    const fallbackUrl = 'https://github.com/mmuramatsu/RibbitLive/releases/latest';
    const resolver = createDesktopReleaseResolver(
      {},
      {
        fallbackUrl,
        cacheTtlMs: 600_000,
        failureCacheTtlMs: 5_000,
        fetchImpl: mockFetch,
        now: () => clock,
      },
    );

    const failed = await resolver.resolveWindowsDownload();
    assert.equal(failed.resolved, false);
    assert.equal(failed.version, null);
    assert.equal(failed.redirectUrl, fallbackUrl);
    assert.equal(fetchCalls, 1);

    // Cached briefly during failure window
    clock += 2_000;
    await resolver.resolveWindowsDownload();
    assert.equal(fetchCalls, 1);

    // Recovers quickly once failure cache expires
    shouldFail = false;
    clock += 4_000;
    const recovered = await resolver.resolveWindowsDownload();
    assert.equal(fetchCalls, 2);
    assert.equal(recovered.resolved, true);
    assert.equal(recovered.version, '0.1.3');
  });
});

describe('handleDesktopReleaseRequest', () => {
  it('serves 302 redirect on /download/windows and JSON metadata on /api/desktop-release', async () => {
    const expectedExeUrl =
      'https://github.com/mmuramatsu/RibbitLive/releases/download/v0.1.1/Ribbit.Live_0.1.1_x64-setup.exe';

    const resolver = createDesktopReleaseResolver(
      {},
      {
        fetchImpl: async () =>
          new Response(
            JSON.stringify({
              version: '0.1.1',
              platforms: {
                'windows-x86_64-nsis': { url: expectedExeUrl },
              },
            }),
            { status: 200, headers: { 'Content-Type': 'application/json' } },
          ),
      },
    );

    const server = createServer((req, res) => {
      const reqUrl = new URL(req.url ?? '/', 'http://127.0.0.1');
      void handleDesktopReleaseRequest(req, res, reqUrl.pathname, resolver).then((handled) => {
        if (!handled) {
          res.writeHead(404);
          res.end();
        }
      });
    });

    await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
    const { port } = server.address() as AddressInfo;
    const baseUrl = `http://127.0.0.1:${port}`;

    try {
      const downloadRes = await fetch(`${baseUrl}/download/windows`, { redirect: 'manual' });
      assert.equal(downloadRes.status, 302);
      assert.equal(downloadRes.headers.get('location'), expectedExeUrl);
      assert.equal(downloadRes.headers.get('cache-control'), 'no-store');

      const trailingSlashRes = await fetch(`${baseUrl}/download/windows/`, { redirect: 'manual' });
      assert.equal(trailingSlashRes.status, 302);
      assert.equal(trailingSlashRes.headers.get('location'), expectedExeUrl);

      const headRes = await fetch(`${baseUrl}/download/windows`, {
        method: 'HEAD',
        redirect: 'manual',
      });
      assert.equal(headRes.status, 302);
      assert.equal(headRes.headers.get('location'), expectedExeUrl);

      const metaRes = await fetch(`${baseUrl}/api/desktop-release`);
      assert.equal(metaRes.status, 200);
      assert.deepEqual(await metaRes.json(), {
        version: '0.1.1',
        downloadUrl: '/download/windows',
        available: true,
      });

      const unknownRes = await fetch(`${baseUrl}/other-route`);
      assert.equal(unknownRes.status, 404);
    } finally {
      await new Promise<void>((resolve) => server.close(() => resolve()));
    }
  });
});
