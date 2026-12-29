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
 * Output: Checks of the local dashboard and its browser-only preferences.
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
        const page = await browser.newPage({ colorScheme: "light" })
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
        await page.locator('html.dark[data-hermes-mode="dark"]').waitFor()
        await page.keyboard.press("Escape")
        const manifest = await page.request.get(origin + "/manifest.webmanifest")
        assert.equal((await manifest.json()).start_url, "./")
        assert.equal(await page.locator('link[rel="manifest"]').count(), 1)
        await page.waitForLoadState("networkidle")
        await checkComposer(page, button)
        const catalog = await checkModelMenu(page, button)
        await button("Add files or links").click()
        await page.getByText(/Text only/).first().waitFor()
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
        await checkAppearance(page)
        await checkAgentModels(page, origin, catalog)
        assert.deepEqual(errors, [])
        console.log("Verified local navigation, messaging setup, model menu, manifest and appearance")
    } finally {
        await browser.close()
    }
}

/**
 * Purpose: Check that a draft enables Send even when a browser defers paint.
 * Input: An empty test chat. Output: An empty editor. Never submit the draft.
 */
async function checkComposer(page, button) {
    const editor = page.locator('[data-slot="composer-rich-input"]:visible').first()
    await editor.focus()
    await editor.evaluate(element => {
        const frame = window.requestAnimationFrame
        try {
            // Suspend only the frame that the editor requests during this input.
            window.requestAnimationFrame = () => 0
            element.textContent = "Unsent draft"
            element.dispatchEvent(new InputEvent("input", {bubbles: true, inputType: "insertText"}))
        } finally {
            window.requestAnimationFrame = frame
        }
    })
    await button("Send").waitFor({timeout: 3000})
    await editor.fill("")
    await button("Talk to Bladerunner").waitFor({timeout: 3000})
}

/**
 * Purpose: Keep old advanced settings links on the shared model picker.
 * Input: A temporary dashboard profile with a saved login.
 * Output: The user sees the same rows and a separate fallback selector.
 */
async function checkAgentModels(page, origin, { model, options }) {
    const path = "/?profile=default#/settings?panel=settings&tab=config%3Amodel" +
        "&agentProfile=default&page=delegation&connection=local"
    await page.goto(origin + path)
    const panel = page.getByTestId("agent-models")
    await panel.getByRole("radiogroup").waitFor({timeout: 15000})
    assert.doesNotMatch(await page.locator("body").innerText(),
        /Mixture of Agents|Subagent Reasoning Effort|Add fallback/)
    const fallback = panel.getByLabel("Codex fallback model")
    await fallback.waitFor()
    assert.equal(await panel.getByTestId("routing-pill").count(), 1)
    const choices = await fallback.locator("option").evaluateAll(items => items.map(item => item.value))
    assert(choices.every(id => !id || id.startsWith("openai-codex/")))
    if (!options || options.levels.length < 2) return
    const field = panel.locator('[data-testid="agent-effort"]').filter({
        has: page.locator('select')
    })
    const selected = panel.locator('input[type="radio"]:checked')
    const modelBefore = await selected.inputValue()
    const index = (await field.evaluateAll(rows => rows.map(row => row.dataset.model))).indexOf(model)
    assert(index >= 0)
    const control = field.nth(index).getByRole("combobox")
    assert.deepEqual(await control.locator("option").evaluateAll(rows => rows.map(r => r.value)),
        ["", ...options.levels])
    const agentDefault = options.levels.find(level => level !== options.default)
    async function choose(level) {
        const reply = page.waitForResponse(r => r.url().includes("/bladerunner/model-reasoning"))
        await control.selectOption(level)
        assert.equal((await reply).status(), 200)
        await page.reload()
        await control.waitFor({timeout: 15000})
        assert.equal(await control.inputValue(), level)
        assert.equal(await selected.inputValue(), modelBefore)
    }
    await choose(agentDefault)
    await page.goto(origin + "/?profile=default#/")
    await checkReasoning(page, {...options, agentDefault})
    await page.goto(origin + path)
    await choose("")
    console.log("Verified agent effort, persistence, chat priority and both resets")
}

/**
 * Purpose: Verify the model default and an explicit reset in a new chat.
 * Input: The real browser and the agent's supported effort levels.
 * Output: No chat override after the test.
 */
async function checkReasoning(page, options) {
    const pill = page.getByTestId("reasoning-pill").first()
    const title = level => level[0].toUpperCase() + level.slice(1)
    const inherited = options.agentDefault || options.default
    const initial = (options.agentDefault ? "Agent · " : "Default · ") + title(inherited)
    const reset = (options.agentDefault ? "Agent default · " : "Model default · ") + title(inherited)
    await page.getByText(initial, {exact: true}).first().waitFor({timeout: 8000})
    const choice = options.levels.find(level => level !== inherited)
    if (!choice) return
    for (const [name, expected] of [
        [title(choice), title(choice) + " · This chat"],
        [reset, initial]
    ]) {
        await pill.click()
        await page.getByRole("menuitemradio", {name, exact: true}).click()
        await page.getByText(expected, {exact:true}).first().waitFor({timeout: 5000})
        assert.equal(await pill.innerText(), expected)
    }
}

/**
 * Purpose: Keep concrete models and per-chat routing rules in separate controls.
 * Input: The open chat and its isolated gateway.
 * Output: A failure if a model is a rule or a disconnected model is selectable.
 */
async function checkModelMenu(page, button) {
    const [response] = await Promise.all([
        page.waitForResponse(r => r.url().includes("/bladerunner/routes")
            && !r.url().includes("probe=false") && r.ok()),
        button(/^Model · /).click()
    ])
    const {modes, models, disconnected, local: localIds, reasoning} = await response.json()
    const menu = page.getByTestId("model-choices").first()
    await menu.waitFor()
    const names = await menu.innerText()
    assert.doesNotMatch(names, /local-auto|local-or-codex|Local only|Fixed|Codex fallback/i)
    const ids = Object.keys({...models, ...disconnected})
    if (localIds.length) assert.match(names, /Local models/i)
    if (ids.some(id => !localIds.includes(id) && !id.startsWith("openai-codex/"))) {
        assert.match(names, /Other providers/i)
    }
    assert.equal(await menu.getByRole("menuitemradio").count(), ids.length)
    if (ids.some(id => id.startsWith("openai-codex/"))) assert.match(names, /Codex/i)
    const disabled = menu.locator('[role="menuitemradio"][aria-disabled="true"]')
    assert(await disabled.count() >= Object.keys(disconnected).length)
    await page.keyboard.press("Escape")
    await menu.waitFor({state: "hidden"})
    const initial = modes["local-auto"]?.[0]
    if (initial && reasoning[initial]) {
        await checkReasoning(page, reasoning[initial])
    }
    const routing = page.getByTestId("routing-pill").first()
    const model = await button(/^Model · /).innerText()
    await routing.click()
    const rule = name => page.getByRole("menuitemradio", {name}).first().waitFor()
    await rule(/^Fixed/)
    if (modes["local-auto"]?.length) await rule(/^Local only/)
    if (modes["local-or-codex"]?.some(id => id.startsWith("openai-codex/"))) {
        await rule(/^Codex fallback/)
    }
    const local = page.getByRole("menuitemradio", {name: /^Local only/})
    if (await local.count() && await local.isChecked() && await local.isEnabled()) {
        await page.getByRole("menuitemradio", {name: /^Fixed/}).click()
        await button("Routing · Fixed").waitFor()
        assert.equal(await button(/^Model · /).innerText(), model)
        await routing.click()
        await local.click()
        await button("Routing · Local only").waitFor()
        assert.equal(await button(/^Model · /).innerText(), model)
    } else {
        await page.keyboard.press("Escape")
    }
    return { model: initial, options: reasoning[initial] }
}

/**
 * Purpose: Test the default on a light OS and preserve explicit choices.
 * Input: A new browser context with Settings open.
 * Output: A failure if a mode ignores the user or changes after reload.
 */
async function checkAppearance(page) {
    const painted = mode => page.locator(`html[data-hermes-mode="${mode}"]`).waitFor()
    const choose = async mode => {
        await page.getByText("Appearance", {exact: true}).last().click()
        await page.locator(`label:has(input[type="radio"][value="${mode}"])`).first().click()
    }
    await choose("light")
    await painted("light")
    await page.reload()
    await page.getByRole("button", {name: "Settings", exact: true}).first().waitFor()
    await painted("light")
    await page.getByRole("button", {name: "Settings", exact: true}).first().click()
    await choose("system")
    await page.emulateMedia({colorScheme: "dark"})
    await painted("dark")
    await page.emulateMedia({colorScheme: "light"})
    await painted("light")
}

main().catch(error => {
    console.error(error.message.replace(/#\S+/g, "#[redacted]"))
    process.exitCode = 1
})
