import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PORT = Number(process.env.ARB_ADMIN_WEB_PORT || 3000);
const ADMIN_API_URL = process.env.ARB_ADMIN_API_URL || 'http://127.0.0.1:8080';

const MIME = {
    '.html': 'text/html; charset=utf-8',
    '.css': 'text/css; charset=utf-8',
    '.js': 'application/javascript; charset=utf-8',
    '.json': 'application/json; charset=utf-8',
    '.png': 'image/png',
    '.svg': 'image/svg+xml'
};

const server = http.createServer((req, res) => {
    const urlPath = (req.url || '/').split('?')[0];

    if (urlPath === '/runtime-config.js') {
        res.writeHead(200, {
            'Content-Type': 'application/javascript; charset=utf-8',
            'Cache-Control': 'no-store'
        });
        res.end(`window.__ARB_ADMIN_CONFIG__ = ${JSON.stringify({ adminApiBase: ADMIN_API_URL, service: 'admin-web' })};\n`);
        return;
    }

    if (urlPath === '/healthz') {
        res.writeHead(200, { 'Content-Type': 'application/json' });
        res.end(JSON.stringify({ ok: true, service: 'arbitrageos-admin-web', port: PORT }));
        return;
    }

    let fileRel = 'index.html';
    if (urlPath !== '/' && urlPath !== '/admin' && urlPath !== '/login') {
        const candidate = path.normalize(urlPath).replace(/^(\.\.(\/|\\|$))+/, '').replace(/^\/+/, '');
        if (fs.existsSync(path.join(__dirname, candidate)) && fs.statSync(path.join(__dirname, candidate)).isFile()) {
            fileRel = candidate;
        }
    }

    const absPath = path.join(__dirname, fileRel);
    const ext = path.extname(absPath).toLowerCase();
    fs.readFile(absPath, (err, buf) => {
        if (err) {
            res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
            res.end('404 Not Found');
            return;
        }
        res.writeHead(200, {
            'Content-Type': MIME[ext] || 'application/octet-stream',
            'Cache-Control': 'no-cache'
        });
        res.end(buf);
    });
});

server.listen(PORT, '0.0.0.0', () => {
    console.log(`[ArbitrageOS Admin-Web] Standalone Admin Console listening on http://127.0.0.1:${PORT} -> arb-admin-api ${ADMIN_API_URL}`);
});
