/**
 * Purpose: Expose agent handles without access to native objects or system APIs.
 * Input: Prompts and options from one workflow module.
 * Output: A private bridge for the Rust host to drain and resolve each batch.
 */
(() => {
    "use strict";
    const stringify = JSON.stringify;
    const parse = JSON.parse;
    const pending = [];
    const unavailable = () => {
        throw new Error("Pass time and random inputs in args for reproducible replay");
    };
    globalThis.Date = undefined;
    Math.random = unavailable;

    globalThis.host = Object.freeze({
        agent(prompt, options = {}) {
            if (typeof prompt !== "string" || !prompt.trim()) {
                throw new TypeError("host.agent requires a non-empty prompt");
            }
            if (!options || typeof options !== "object" || Array.isArray(options)) {
                throw new TypeError("host.agent options must be an object");
            }
            // Capture the options at call time, before the caller can mutate them.
            const request = stringify({ prompt, options });
            const result = new Promise(resolve => pending.push({ request, resolve }));
            return Object.freeze({ wait: () => result });
        },
    });

    return {
        requests() {
            return "[" + pending.map(item => item.request).join(",") + "]";
        },
        settle(json) {
            const replies = parse(json);
            const batch = pending.splice(0);
            for (let i = 0; i < batch.length; i++) {
                batch[i].resolve(replies[i]);
            }
        },
    };
})()
