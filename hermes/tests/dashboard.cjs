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
        await checkSkin(page, "dark")
        await checkComposer(page, button)
        const catalog = await checkModelMenu(page, button)
        await checkLayouts(page, button)
        assert.equal(await button("Add files or links").count(), 0)
        for (const name of SECTIONS) {
            await button(name).click()
            await page.waitForLoadState("networkidle")
            assert.doesNotMatch(await page.locator("body").innerText(), /\b(Hermes|Nous)\b/)
            if (name === "Connections") {
                await page.getByText("Messaging", {exact:true}).first().click()
                assert.doesNotMatch(await page.locator("body").innerText(), /\b(Hermes|Nous)\b/)
                await page.getByText("BlueBubbles (iMessage)", {exact:true}).first().click()
                await page.getByText("Webhook port", {exact:true}).first().waitFor()
                await page.keyboard.press("Escape")
            }
        }
        await checkSettingsPages(page, button)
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
    await checkSkin(page, "light")
    await checkAccent(page)
    const desktop = page.viewportSize()
    await page.setViewportSize({width: 320, height: 568})
    const modes = page.locator(".appearance-thumbs:visible").first()
    await modes.waitFor()
    const fits = await modes.evaluate(group => {
        const card = group.closest(".global-settings-card")
        return card.scrollWidth <= card.clientWidth + 1 &&
            group.scrollWidth <= group.clientWidth + 1
    })
    assert(fits, "Color mode previews overflow the smallest phone layout")
    await page.setViewportSize(desktop)
    await page.reload()
    await page.getByRole("button", {name: "Settings", exact: true}).first().waitFor()
    await painted("light")
    await page.getByRole("button", {name: "Settings", exact: true}).first().click()
    await choose("system")
    await page.emulateMedia({colorScheme: "dark"})
    await painted("dark")
    await page.emulateMedia({colorScheme: "light"})
    await painted("light")
    await page.getByRole("button", {name: "Settings", exact: true}).first().click()
    await choose("dark")
    await painted("dark")
}

/**
 * Purpose: Detect a menu that fits the viewport but falls outside its parent.
 * Input: A visible menu, after the opening animation.
 * Output: A failure if a corner is clipped or a row cannot fit horizontally.
 */
async function checkPopup(page) {
    const menu = page.locator('[role="menu"]:visible').last()
    await menu.waitFor({timeout: 6000})
    await page.waitForFunction(() => {
        const menu = [...document.querySelectorAll('[role="menu"]')]
            .filter(node => node.getClientRects().length).at(-1)
        if (!menu || menu.clientHeight < 40) return false
        const {left, top, right, bottom} = menu.getBoundingClientRect()
        for (const x of [left + 10, right - 10]) {
            for (const y of [top + 10, bottom - 10]) {
                if (!menu.contains(document.elementFromPoint(x, y))) return false
            }
        }
        return menu.scrollWidth <= menu.clientWidth + 1
    }, null, {timeout: 4000})
    await page.keyboard.press("Escape")
    await menu.waitFor({state: "hidden"})
}

/**
 * Purpose: Check the real agent sheet, including its nested controls.
 * Input: The active test agent, an empty draft and the dashboard navigation.
 * Output: The original editor and viewport. No model preferences change.
 */
async function checkLayouts(page, button) {
    const desktop = page.viewportSize()
    for (const width of [390, 320]) {
        await page.setViewportSize({width, height: width === 390 ? 844 : 568})
        for (const id of ["model-pill", "routing-pill", "reasoning-pill"]) {
            const trigger = page.getByTestId(id).first()
            if (id === "reasoning-pill" && !await trigger.count()) continue
            await trigger.click({timeout: 6000})
            await checkPopup(page)
        }
    }

    await page.setViewportSize({width: 984, height: 640})
    await button("Agents").click()
    await page.locator(".agent-directory-card:visible").first().click()
    await page.getByText("AI model", {exact: true}).filter({visible: true}).first().click()
    const sheet = page.locator(".agent-sheet")
    const routing = sheet.getByTestId("routing-pill")
    await routing.waitFor({timeout: 15000})
    for (const [width, height] of [[984, 640], [390, 844], [320, 568], [780, 345]]) {
        await page.setViewportSize({width, height})
        await routing.click()
        await checkPopup(page)
        assert(await sheet.isVisible(), "Escape dismissed the whole sheet")
        if (height >= 568) {
            assert.equal(await sheet.evaluate(node => node.scrollTop), 0)
            assert(await sheet.locator(".agent-sheet-close").evaluate(node => {
                const rect = node.getBoundingClientRect()
                return rect.top >= 0 && rect.bottom <= innerHeight
            }), "Sheet close button is out of reach")
        }
        assert(await sheet.evaluate(node => node.scrollWidth <= node.clientWidth + 1))
        const positions = await sheet.locator(".agent-choice-radio").evaluateAll(
            rows => rows.map(row => Math.round(row.getBoundingClientRect().left)))
        assert(positions.length > 0)
        assert(Math.max(...positions) - Math.min(...positions) <= 1)
    }
    await page.setViewportSize(desktop)
    const search = sheet.getByPlaceholder("Find a model")
    await search.fill("zz-no-such-model-zz")
    await sheet.locator(".agent-sheet-search-empty").waitFor()
    await page.keyboard.press("Escape")
    await sheet.locator(".agent-model-row").first().waitFor()
    assert.equal(await search.inputValue(), "")
    await page.keyboard.press("Escape")
    await sheet.waitFor({state: "hidden"})
    await button("Chats").click()
    console.log("Verified chat menus, sheet bounds, radio alignment and keyboard dismissal")
}

/**
 * Purpose: Keep unsupported integration offers out of the local dashboard.
 * Input: A test profile and the main sidebar.
 * Output: Settings is open. No account, voice, backup or diagnostic action runs.
 */
async function checkSettingsPages(page, button) {
    const visible = text => page.getByText(text, {exact: true}).filter({visible: true}).last()
    const check = async () => assert.doesNotMatch(
        await page.locator("body").innerText(), /\b(Hermes|Nous)\b|Bladerunner Cloud/i)
    await button("Agents").click()
    await page.locator(".agent-directory-card:visible").first().click()
    await visible("Voice").click()
    await page.waitForLoadState("networkidle")
    await check()
    for (const name of ["Backup", "System", "Advanced", "Providers & Keys"]) {
        await button("Settings").click()
        await visible(name).click()
        await page.waitForLoadState("networkidle")
        await check()
    }
    await button("Settings").click()
}

/**
 * Purpose: Make sure that an accent choice changes the UI and preserves status colors.
 * Input: The Appearance panel in the isolated profile.
 * Output: A failure if the panel ignores the choice. Restore the default blue.
 */
async function checkAccent(page) {
    const palette = () => page.evaluate(() => {
        const style = getComputedStyle(document.documentElement)
        return {
            action: style.getPropertyValue("--portal-surface-brand"),
            online: style.getPropertyValue("--portal-status-online"),
            selection: style.getPropertyValue("--portal-nav-fill-selected")
        }
    })
    const blue = await palette()
    await page.locator("label[data-accent='violet']").click()
    await page.locator("html[data-portal-accent='violet']").waitFor()
    const violet = await palette()
    assert.notEqual(blue.action, violet.action)
    assert.notEqual(blue.selection, violet.selection)
    assert.equal(blue.online, violet.online)
    await page.locator("label[data-accent='blue'][title='Blue']").click()
    await page.locator("html:not([data-portal-accent])").waitFor()
    assert.deepEqual(await palette(), blue)
}

/**
 * Purpose: Verify the default shell and its contrast after the mode changes.
 * Input: The isolated page and the selected light or dark mode.
 * Output: A test failure if the skin, rail sheet or palette is absent.
 */
async function checkSkin(page, mode) {
    const result = await page.evaluate(async () => {
        const style = getComputedStyle(document.documentElement)
        const rail = document.querySelector(".portal-nav-row-icon")
        const mask = getComputedStyle(rail).maskImage
        const asset = mask.match(/url\(["']?([^"')]+)/)?.[1]
        if (!asset) throw new Error("Missing navigation artwork")
        const image = new Image()
        image.src = asset
        await image.decode()
        const color = key => style.getPropertyValue(key).trim().toLowerCase()
        return {
            labelSize: parseFloat(getComputedStyle(
                document.querySelector(".portal-nav-row-label")
            ).fontSize),
            iconSize: rail.getBoundingClientRect().width,
            action: color("--portal-surface-brand"),
            onAction: color("--portal-text-on-brand"),
            online: color("--portal-status-online"),
            sidebar: color("--theme-sidebar-seed"),
            secondary: color("--br-dim"),
            field: color("--br-prompt"),
            edge: color("--br-rim"),
            canvas: color("--theme-background-seed"),
            ink: color("--theme-foreground"),
            sheet: [image.naturalWidth, image.naturalHeight],
            overflow: document.documentElement.scrollWidth > innerWidth + 1
        }
    })
    assert.equal(result.canvas, mode === "dark" ? "#0c0c0c" : "#ffffff")
    assert.equal(result.ink, mode === "dark" ? "#f2f2f2" : "#161616")
    assert(result.labelSize >= 16, "Navigation labels are too small")
    assert(result.iconSize >= 20, "Navigation icons are too small")
    assert(contrast(result.onAction, result.action) >= 4.5, "Faint primary action")
    assert(contrast(result.online, result.sidebar) >= 4.5, "Faint online status")
    assert(contrast(result.secondary, result.field) >= 7, "Faint placeholder")
    assert(contrast(result.edge, result.field) >= 3, "Faint composer outline")
    assert.equal(result.sheet[0], result.sheet[1])
    assert(result.sheet[0] >= 192)
    assert(!result.overflow)
}

/**
 * Purpose: Measure the contrast of two opaque sRGB colors.
 * Input: Two hex colors with three or six digits.
 * Output: The ratio of the lighter luminance to the darker luminance.
 */
function contrast(a, b) {
    const luminance = hex => {
        const digits = hex.slice(1)
        const rgb = digits.length === 3
            ? digits.replace(/./g, digit => digit + digit)
            : digits
        assert.match(rgb, /^[0-9a-f]{6}$/)
        const [red, green, blue] = rgb.match(/../g).map(channel => {
            const value = parseInt(channel, 16) / 255
            return value <= 0.04045
                ? value / 12.92
                : ((value + 0.055) / 1.055) ** 2.4
        })
        return 0.2126 * red + 0.7152 * green + 0.0722 * blue + 0.05
    }
    const ratio = luminance(a) / luminance(b)
    return Math.max(ratio, 1 / ratio)
}

main().catch(error => {
    console.error(error.message.replace(/#\S+/g, "#[redacted]"))
    process.exitCode = 1
})
