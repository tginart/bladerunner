/**
 * Purpose: Exercise the installed browser app on an isolated local gateway.
 * Input: BLADERUNNER_BIN, HERMES_HOME, Playwright and a local Chromium binary.
 * Output: Failures for broken routes, external requests or stale product copy.
 */
const assert = require("node:assert/strict")
const { execFileSync } = require("node:child_process")
const { chromium } = require("playwright")

const SECTIONS = ["Chats", "Agents", "Connections", "Skills & Plugins",
    "Library", "Routines", "Inbox", "Settings"]

/**
 * Purpose: Use the launch ticket in memory. Do not include it in test output.
 * Input: A private English-language test profile and the packaged launcher.
 * Output: A browser session that reads local settings without any writes.
 */
async function main() {
    assert(process.env.HERMES_HOME && process.env.BLADERUNNER_BIN)
    const launch = execFileSync(process.env.BLADERUNNER_BIN,
        ["hermes", "webapp", "--no-open"], { encoding: "utf8" })
    const ticket = launch.match(/http:\/\/127\.0\.0\.1:\d+\/webapp\/launch#\S+/)?.[0]
    if (!ticket) throw new Error("Expected the gateway's loopback launch URL")
    const { origin, host } = new URL(ticket)
    const browser = await chromium.launch({executablePath: process.env.CHROMIUM_BIN})
    try {
        const page = await browser.newPage()
        const errors = []
        await page.route("**/*", route => {
            const url = new URL(route.request().url())
            if (url.protocol.startsWith("http") && url.origin !== origin) {
                errors.push("External request to " + url.host)
                return route.abort()
            }
            return route.continue()
        })
        page.on("websocket", ws => {
            if (new URL(ws.url()).host !== host) errors.push("External WebSocket")
        })
        page.on("response", response => {
            const { pathname } = new URL(response.url())
            if (response.status() >= 400) errors.push(response.status() + " " + pathname)
        })
        page.on("pageerror", err => errors.push(err.name))
        await page.goto(ticket)
        const button = name => page.getByRole("button", { name, exact: true }).first()
        await button("Chats").waitFor()
        await page.keyboard.press("Escape")
        const manifest = await page.request.get(origin + "/manifest.webmanifest")
        assert.equal((await manifest.json()).start_url, "./")
        assert.equal(await page.locator('link[rel="manifest"]').count(), 1)
        await button("Add files or links").click()
        await page.getByText(/Text only/).first().waitFor()
        await page.keyboard.press("Escape")
        await Promise.all([
            page.waitForResponse(r => r.url().includes("/bladerunner/routes") && r.ok()),
            button(/^Model · /).click(),
        ])
        await page.keyboard.press("Escape")
        for (const name of SECTIONS) {
            await button(name).click()
            await page.waitForLoadState("networkidle")
            assert.doesNotMatch(await page.locator("body").innerText(), /\b(Hermes|Nous)\b/)
            if (name === "Connections") {
                await page.getByText("Messaging", {exact:true}).first().click()
                await page.getByText("BlueBubbles (iMessage)", {exact:true}).first().click()
                await page.getByText("Webhook port", {exact:true}).first().waitFor()
                await page.keyboard.press("Escape")
            }
        }
        assert.deepEqual(errors, [])
        console.log("Verified local navigation, messaging setup, model menu and manifest")
    } finally {
        await browser.close()
    }
}

main().catch(error => {
    console.error(error.message.replace(/#\S+/g, "#[redacted]"))
    process.exitCode = 1
})
