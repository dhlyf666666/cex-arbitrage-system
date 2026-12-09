import http from 'node:http';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));

const ADMIN_WEB_PORT = Number(process.env.ARB_ADMIN_WEB_PORT || 3000);
const DESK_WEB_PORT = Number(process.env.ARB_DESK_WEB_PORT || 3001);
const ADMIN_API_URL = process.env.ARB_ADMIN_API_URL || 'http://127.0.0.1:8080';
const DESK_API_URL = process.env.ARB_DESK_API_URL || 'http://127.0.0.1:8081';

const MIME_TYPES = {
    '.html': 'text/html; charset=utf-8',
    '.css': 'text/css; charset=utf-8',
    '.js': 'application/javascript; charset=utf-8',
    '.json': 'application/json; charset=utf-8',
    '.png': 'image/png',
    '.svg': 'image/svg+xml'
};

function createFrontendAppServer(defaultPortal, port) {
    return http.createServer((req, res) => {
        const urlPath = (req.url || '/').split('?')[0];

        if (urlPath === '/runtime-config.js') {
            const cfg = {
                adminApiBase: ADMIN_API_URL,
                deskApiBase: DESK_API_URL,
                defaultPortal,
                frontendPort: port
            };
            res.writeHead(200, {
                'Content-Type': 'application/javascript; charset=utf-8',
                'Cache-Control': 'no-store'
            });
            res.end(`window.__ARB_FRONTEND_CONFIG__ = ${JSON.stringify(cfg)};\n`);
            return;
        }

        if (urlPath === '/healthz') {
            res.writeHead(200, { 'Content-Type': 'application/json' });
            res.end(JSON.stringify({ ok: true, app: `arbitrageos-${defaultPortal}-web`, port }));
            return;
        }

        let fileRel = 'index.html';
        if (urlPath !== '/' && urlPath !== '/admin' && urlPath !== '/desk') {
            const candidate = path.normalize(urlPath).replace(/^(\.\.(\/|\\|$))+/, '').replace(/^\/+/, '');
            if (fs.existsSync(path.join(__dirname, candidate)) && fs.statSync(path.join(__dirname, candidate)).isFile()) {
                fileRel = candidate;
            }
        }

        const absPath = path.join(__dirname, fileRel);
        const ext = path.extname(absPath).toLowerCase();
        const contentType = MIME_TYPES[ext] || 'application/octet-stream';

        fs.readFile(absPath, (err, buf) => {
            if (err) {
                res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
                res.end('404 Not Found');
                return;
            }
            res.writeHead(200, {
                'Content-Type': contentType,
                'Cache-Control': 'no-cache'
            });
            res.end(buf);
        });
    });
}

const adminServer = createFrontendAppServer('admin', ADMIN_WEB_PORT);
adminServer.listen(ADMIN_WEB_PORT, '0.0.0.0', () => {
    console.log(`[ArbitrageOS Frontend] Separated Admin Console Web listening on http://127.0.0.1:${ADMIN_WEB_PORT}/admin  -> Admin-API ${ADMIN_API_URL}`);
});

if (DESK_WEB_PORT > 0 && DESK_WEB_PORT !== ADMIN_WEB_PORT) {
    const deskServer = createFrontendAppServer('desk', DESK_WEB_PORT);
    deskServer.listen(DESK_WEB_PORT, '0.0.0.0', () => {
        console.log(`[ArbitrageOS Frontend] Separated Observation Desk Web listening on http://127.0.0.1:${DESK_WEB_PORT}/desk   -> Desk-API  ${DESK_API_URL}`);
    });
}
