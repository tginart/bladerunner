/**
 * Purpose: Test the packaged sign-in page with a disposable WebAuthn device.
 * Input: BLADERUNNER_BIN, Playwright Chromium or WebKit, and OpenSSL.
 * Output: A test result. The test uses a temporary profile on loopback only.
 */
const assert = require("node:assert/strict")
const {execFileSync, spawn} = require("node:child_process")
const {randomUUID} = require("node:crypto")
const {once} = require("node:events")
const fs = require("node:fs")
const http = require("node:http")
const https = require("node:https")
const net = require("node:net")
const os = require("node:os")
const path = require("node:path")
const {setTimeout: wait} = require("node:timers/promises")
const {chromium, webkit} = require("playwright")

const WEBKIT = process.argv.includes("--webkit")
const HOST = "bladerunner.test"
const LOOPBACK = "127.0.0.1"
const CLI = process.env.BLADERUNNER_BIN
const TARGET = "/manifest.webmanifest"

/**
 * Purpose: Exercise real cookies and RP checks without a public DNS record.
 * Input: A unique local directory and a fresh account.
 * Output: A verified sign-in, logout and password recovery.
 */
async function main() {
    assert(CLI && path.isAbsolute(CLI))
    const home = fs.mkdtempSync(path.join(os.tmpdir(), "br-passkeys-"))
    const password = randomUUID()
    let browser, proxy, gateway, tunnel
    try {
        const port = await freePort()
        proxy = startProxy(home, port)
        await once(proxy, "listening")
        const origin = "https://" + HOST + ":" + proxy.address().port
        const env = {
            HOME: home, PATH: process.env.PATH, BLADERUNNER_HOME: process.env.BLADERUNNER_HOME,
            HERMES_HOME: path.join(home, "profile")
        }
        fs.mkdirSync(env.HERMES_HOME)
        fs.writeFileSync(path.join(env.HERMES_HOME, "config.yaml"), [
            "model: {provider: bladerunner, default: local-auto}",
            "webapp:", "  enabled: true", "  host: " + LOOPBACK, "  port: " + port,
            "  public_url: " + origin, ""
        ].join("\n"))
        execFileSync(CLI, ["hermes", "webapp", "password", "--username", "owner",
            "--password-stdin"], {input: password + "\n", env, stdio: ["pipe","ignore","pipe"]})
        gateway = spawn(CLI, ["hermes", "gateway", "run", "--external-supervisor"],
            {env, stdio: "ignore"})
        if (WEBKIT) {
            tunnel = mapHost(proxy.address().port)
            await once(tunnel, "listening")
            browser = await webkit.launch({
                proxy: {server: "http://" + LOOPBACK + ":" + tunnel.address().port}
            })
        } else {
            browser = await chromium.launch({
                executablePath: process.env.CHROMIUM_BIN, chromiumSandbox: true,
                args: ["--host-resolver-rules=MAP " + HOST + " " + LOOPBACK, "--no-proxy-server"]
            })
        }
        const page = await browser.newPage({ignoreHTTPSErrors: true})
        page.setDefaultTimeout(10000)
        await waitForLogin(gateway, port, origin)
        assert.equal((await page.goto(origin + "/login")).status(), 200)
        if (WEBKIT) {
            await verifyWebKitSetup(page, origin, password)
            console.log("Verified WebKit origin, password and passkey setup")
            return
        }
        await exercise(page, origin, password)
        console.log("Verified enrollment, passkey sign-in, session reuse, logout and password fallback")
    } finally {
        await browser?.close()
        proxy?.close()
        tunnel?.close()
        if (gateway && gateway.exitCode === null) {
            const exited = once(gateway, "exit")
            gateway.kill("SIGTERM")
            await exited
        }
        fs.rmSync(home, {recursive: true, force: true})
    }
}

/**
 * Purpose: Test the real WebKit request. A null Origin must fail before setup.
 * Input: An isolated HTTPS gateway with an owner password.
 * Output: A visible enrollment button. Do not ask for OS credentials.
 */
async function verifyWebKitSetup(page, origin, password) {
    await page.goto(origin + "/login?setup=1")
    await page.locator("input[name=username]").fill("owner")
    await page.locator("input[name=password]").fill(password)
    const pending = page.waitForResponse(r => r.url() === origin + "/auth/password-login")
    await page.getByRole("button", {name: "Continue", exact: true}).click()
    const result = await pending
    assert.equal(await result.request().headerValue("origin"), origin)
    assert.equal(result.status(), 200)
    assert.equal((await result.json()).publicKey.rp.id, HOST)
    await page.getByRole("button", {name: "Create passkey", exact: true}).waitFor()
}

/**
 * Purpose: Keep the password and authenticator in this test process.
 * Input: A browser, a test HTTPS origin and a random password.
 * Output: A failure on an unexpected session or a rejected valid ceremony.
 */
async function exercise(page, origin, password) {
    const client = await page.context().newCDPSession(page)
    await client.send("WebAuthn.enable", {enableUI: false})
    const {authenticatorId} = await client.send("WebAuthn.addVirtualAuthenticator", {
        options: {protocol: "ctap2", ctap2Version: "ctap2_1", transport: "internal",
            hasResidentKey: true, hasUserVerification: true, isUserVerified: true,
            automaticPresenceSimulation: true}
    })
    const presence = enabled => client.send("WebAuthn.setAutomaticPresenceSimulation",
        {authenticatorId, enabled})
    const post = (route, data = {}) => page.evaluate(async ({route, data}) => {
        const response = await fetch(route, {
            method: "POST", headers: {"Content-Type": "application/json"},
            body: JSON.stringify(data), redirect: "manual"
        })
        return response.status
    }, {route, data})
    const me = () => page.evaluate(async () => (await fetch("/api/auth/me")).status)
    const login = origin + "/login?next=" + TARGET
    const button = name => page.getByRole("button", {name, exact: true})
    const enter = async name => {
        await page.locator("input[name=username]").fill("owner")
        await page.locator("input[name=password]").fill(password)
        await button(name).click()
    }
    await page.goto(login)
    assert.equal(await me(), 401)
    const url = new URL(origin)
    for (const other of ["https://other.test", "null"]) {
        const rejected = await page.request.post(
            "https://" + LOOPBACK + ":" + url.port + "/auth/passkey/options",
            {data: {}, headers: {Host: url.host, Origin: other}}
        )
        assert.equal(rejected.status(), 403)
    }
    assert.equal(await post("/auth/password-login", {
        provider: "basic", username: "owner", password: "incorrect", enroll_passkey: true
    }), 401)
    await enter("Continue")
    await button("Create passkey").click()
    await page.waitForURL(origin + TARGET)
    assert.equal(await me(), 200)
    const {credentials} = await client.send("WebAuthn.getCredentials", {authenticatorId})
    assert.equal(credentials.length, 1)
    assert.equal(credentials[0].rpId, HOST)
    assert(credentials[0].isResidentCredential)
    await presence(false)
    await post("/auth/logout")
    assert.equal(await me(), 401)
    await page.goto(login)
    const signIn = button("Sign in with a passkey")
    await signIn.waitFor()
    const assertion = page.waitForRequest(r => r.url().endsWith("/auth/passkey/sign-in"))
    await presence(true)
    await signIn.click()
    const signed = (await assertion).postDataJSON()
    await page.waitForURL(origin + TARGET)
    assert.equal(await me(), 200)
    await page.goto(login)
    assert.equal(page.url(), origin + TARGET)
    await post("/auth/logout")
    assert.equal(await post("/auth/passkey/sign-in", signed), 400)
    await post("/auth/passkey/options")
    assert.equal(await post("/auth/passkey/sign-in", signed), 401)
    assert.equal(await me(), 401)
    await presence(false)
    await page.goto(login)
    await signIn.click()
    await button("Use password instead").click()
    await enter("Sign in")
    await page.waitForURL(origin + TARGET)
    assert.equal(await me(), 200)
    assert.equal(await post("/auth/passkey/register", {credential: {}}), 400)
    await post("/auth/logout")
    assert.equal(await me(), 401)
}

/**
 * Purpose: Wait for the real login page before Chromium can receive an empty 503.
 * Input: The test gateway, its loopback port and the public test origin.
 * Output: A ready listener or a failure with the last HTTP status.
 */
async function waitForLogin(gateway, port, origin) {
    const deadline = Date.now() + 30000
    const headers = {host: new URL(origin).host, "x-forwarded-proto": "https"}
    let status
    while (Date.now() < deadline) {
        assert.equal(gateway.exitCode, null, "Test gateway exited")
        status = await new Promise((resolve, reject) => {
            const req = http.get({
                host: LOOPBACK, port, path: "/login", headers,
                signal: AbortSignal.timeout(2000)
            }, response => {
                response.resume()
                resolve(response.statusCode)
            })
            req.on("error", err => {
                if (err.code === "ECONNREFUSED") resolve("no listener")
                else reject(err)
            })
        })
        if (status === 200) return
        if (status !== "no listener" && status !== 503) {
            assert.fail("Unexpected login status: " + status)
        }
        await wait(250)
    }
    assert.fail("Login did not become ready: " + status)
}

async function freePort() {
    const server = http.createServer().listen(0, LOOPBACK)
    await once(server, "listening")
    const port = server.address().port
    server.close()
    return port
}

/**
 * Purpose: Reproduce the HTTPS reverse proxy on an isolated test origin.
 * Input: An unused directory and the gateway port.
 * Output: A local HTTPS server. The test never installs its certificate.
 */
function startProxy(home, port) {
    const key = path.join(home, "test.key")
    const cert = path.join(home, "test.crt")
    execFileSync("openssl", ["req", "-x509", "-newkey", "rsa:2048", "-days", "1",
        "-nodes", "-subj", "/CN=" + HOST, "-keyout", key, "-out", cert], {stdio:"ignore"})
    const tls = {key: fs.readFileSync(key), cert: fs.readFileSync(cert)}
    return https.createServer(tls, (req, res) => {
        if (req.headers.host !== HOST + ":" + req.socket.localPort) {
            res.writeHead(403).end()
            return
        }
        const upstream = http.request({
            host: LOOPBACK, port, path: req.url, method: req.method,
            headers: {...req.headers, "x-forwarded-proto": "https"}
        }, response => {
            res.writeHead(response.statusCode, response.headers)
            response.pipe(res)
        })
        upstream.on("error", () => res.writeHead(503).end())
        req.pipe(upstream)
    }).listen(0, LOOPBACK)
}

/**
 * Purpose: Map one test hostname to loopback in WebKit without a DNS change.
 * Input: The port of the test TLS server.
 * Output: A CONNECT proxy that refuses all other destinations.
 */
function mapHost(port) {
    const tunnel = http.createServer((req, res) => res.writeHead(403).end())
    tunnel.on("connect", (req, client, head) => {
        if (req.url !== HOST + ":" + port) {
            return client.end("HTTP/1.1 403 Forbidden\r\n\r\n")
        }
        const target = net.connect(port, LOOPBACK, () => {
            client.write("HTTP/1.1 200 Connection Established\r\n\r\n")
            target.write(head)
            target.pipe(client)
            client.pipe(target)
        })
        client.on("error", () => target.destroy())
        target.on("error", () => client.destroy())
        client.on("close", () => target.destroy())
    })
    return tunnel.listen(0, LOOPBACK)
}

main().catch(error => {
    console.error(error.name, error.message.slice(0, 220))
    process.exitCode = 1
})
