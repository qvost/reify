({ term, goal, inputOnly = false, facetsOnly = false, expectedPage = null }) => {
    const page = location.href;
    if (expectedPage !== null && page !== expectedPage) return { acted: false };
    // Count every visited element, including nodes in open shadow roots. An
    // incomplete scan cannot establish that a control is safe to activate.
    const elements = [], roots = [{ root: document, depth: 0 }];
    for (let i = 0; i < roots.length; i++) {
        const { root, depth } = roots[i];
        const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT);
        for (let node = walker.nextNode(); node; node = walker.nextNode()) {
            if (elements.length >= 8192) return { acted: false };
            elements.push(node);
            if (node.shadowRoot) {
                if (depth >= 8 || roots.length >= 256) return { acted: false };
                roots.push({ root: node.shadowRoot, depth: depth + 1 });
            }
        }
    }
    const forbidden = /password|passwd|signature|email|tel|phone|address|account|user|customer|token|secret|csrf|xsrf|session|credential|cookie|api[-_]?key|payment|card|delete|checkout|(?:^|[\W_])(?:auth|authorization|key|keys|sid|jwt|nonce|otp|pwd)(?:$|[\W_])/i;
    const destructive = /(?:^|[^a-z0-9])(delete|remove|create|update|send|checkout|pay|buy|logout|signout|purchase|reset|destroy|unsubscribe|log\s*out|sign\s*out)(?:$|[^a-z0-9])/i;
    const unsafeText = text => {
        try { text = decodeURIComponent(text); } catch { return true; }
        if (/%[0-9a-f]{2}/i.test(text)) return true;
        return destructive.test(text.replace(/([a-z])([A-Z])/g, "$1 $2"));
    };
    const discovery = /search|query|find|filter|(?:^|\W)q(?:$|\W)/i;
    const publicChoice = /(?:^|\W)(category|categories|type|sort|order|status|tag|tags|language|region|format|level|period|filter)(?:$|\W)/i;
    const metadata = (element, content = true) => [
        ...["type", "name", "id", "placeholder", "aria-label", "autocomplete",
            "title", "action", "formaction", "href", "data-tab", "aria-controls", "role"].map(name => element.getAttribute(name) || ""),
        ...Array.from(element.labels || [], label => label.textContent || ""),
        content && element.matches("button, a, [role], [data-tab], input[type=submit], input[type=button]")
            ? (element.textContent || "") + " " + (element.value || "") : ""
    ].join(" ");
    const secretLike = value => {
        const lower = value.toLowerCase();
        const parts = lower.split(/[^a-z0-9]+/).filter(Boolean);
        return /^[a-f0-9]{16,}$/i.test(value) ||
            /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i.test(value) ||
            /^[a-z0-9_-]+\.[a-z0-9_-]+\.[a-z0-9_-]+$/i.test(value) ||
            /^(?:bearer|basic|token|secret|csrf|xsrf|session|auth|sk-|sk_|ghp_|github_pat_|glpat-|xox|akia|eyj)/i.test(value) ||
            parts.some(part => ["secret", "token", "password", "passwd", "credential"].includes(part) ||
                part.length >= 24 || part.length >= 16 && /^[a-f0-9]+$/i.test(part));
    };
    const hiddenDefault = control => {
        if (control.tagName !== "INPUT" || control.type !== "hidden" || !control.name ||
            control.matches(":disabled")) return null;
        const value = control.getAttribute("value");
        const text = `${metadata(control)} ${value || ""}`;
        if (value === null || value !== control.value || value.trim() === "" || value.length > 64 ||
            !/^[A-Za-z0-9][A-Za-z0-9_.:-]*$/.test(value) || forbidden.test(text) ||
            unsafeText(text) || secretLike(value)) return null;
        return value;
    };
    const ancestors = element => {
        const chain = [];
        for (let node = element; node; node = node.assignedSlot || node.parentElement || node.getRootNode().host) {
            if (chain.length >= 128) return null;
            chain.push(node);
        }
        return chain;
    };
    const visible = element => {
        const chain = ancestors(element);
        return element.isConnected && !element.matches(":disabled") && !element.readOnly && chain &&
            chain.every(node => !node.matches('[hidden], [inert], [aria-hidden="true"], [aria-disabled="true"], dialog:not([open])') &&
                !["hidden", "collapse"].includes(getComputedStyle(node).visibility) && getComputedStyle(node).display !== "none") &&
            element.getClientRects().length > 0;
    };
    const closest = (element, selector) => ancestors(element)?.find(node => node.matches(selector)) || null;
    const formOf = element => element.form || closest(element, "form");
    const attemptedKey = Symbol.for("reify.discovery.attempted");
    const attempted = window[attemptedKey] ||= new WeakSet();
    const searchInput = element =>
        (element.tagName === "INPUT" && ["text", "search"].includes(element.type) ||
            element.tagName === "TEXTAREA" || element.isContentEditable) &&
        (element.type === "search" || element.matches('[role="searchbox"], [role="combobox"]') ||
            discovery.test(metadata(element)) || closest(element, 'search, [role="search"]'));
    const safeOption = value => value.length <= 64 && /^[A-Za-z0-9 .,:&/()+_'!-]*$/.test(value) &&
        !secretLike(value) && !unsafeText(value) && !/^\s*(?:javascript|vbscript|data):/i.test(value);
    const safeChoiceOption = option => {
        const text = `${option.label} ${option.textContent} ${closest(option, 'optgroup')?.label || ''}`;
        return safeOption(option.value) && !forbidden.test(text) && !unsafeText(text);
    };
    // Named controls can shadow native form properties such as action/method.
    const formProperty = (form, name) => Object.getOwnPropertyDescriptor(HTMLFormElement.prototype, name).get.call(form);
    const safeUrl = href => {
        try {
            const url = new URL(href, location.href);
            return ["http:", "https:"].includes(url.protocol) && url.origin === location.origin &&
                !url.username && !url.password && !unsafeText(url.pathname + " " + url.search);
        } catch { return false; }
    };
    const safe = element => {
        if (!visible(element) || forbidden.test(metadata(element)) || unsafeText(metadata(element))) return false;
        const chain = ancestors(element);
        for (const host of chain.filter(node => node.shadowRoot)) {
            if (forbidden.test(metadata(host)) || unsafeText(metadata(host)) ||
                (host.hasAttribute("action") && !safeUrl(host.getAttribute("action"))) ||
                (host.hasAttribute("formaction") && !safeUrl(host.getAttribute("formaction"))) ||
                ["method", "formmethod"].some(name => host.hasAttribute(name) && host.getAttribute(name).toLowerCase() !== "get") ||
                ["target", "formtarget"].some(name => host.hasAttribute(name) && !["", "_self"].includes(host.getAttribute(name)))) return false;
            const walker = document.createTreeWalker(host.shadowRoot, NodeFilter.SHOW_ELEMENT);
            let count = 0;
            for (let node = walker.nextNode(); node; node = walker.nextNode()) {
                if (++count > 1024) return false;
                if (node.matches("input") && (forbidden.test(metadata(node)) || unsafeText(metadata(node)))) return false;
            }
        }
        if (element.type === "reset" || element.hasAttribute("download")) return false;
        if (element.hasAttribute("href") && (!safeUrl(element.getAttribute("href")) ||
            (element.target && element.target !== "_self"))) return false;
        if (element.hasAttribute("formmethod") && (element.formMethod || element.getAttribute("formmethod") || "").toLowerCase() !== "get") return false;
        if (element.hasAttribute("formtarget") && (element.formTarget || element.getAttribute("formtarget") || "") !== "_self") return false;
        if (element.hasAttribute("formaction") && !safeUrl(element.formAction || element.getAttribute("formaction") || "")) return false;
        const form = formOf(element);
        if (!form) return !/(?:^|\W)submit(?:$|\W)/i.test(metadata(element));
        // Public search forms may mention accounts in surrounding prose. Field
        // metadata and every associated control retain the full private-data guard.
        const formText = searchInput(element)
            ? form.textContent.replace(/\b(?:users?|accounts?)\b/gi, "") : form.textContent;
        if (forbidden.test(metadata(form, false) + " " + formText) ||
            unsafeText(metadata(form, false) + " " + form.textContent)) return false;
        const fields = formProperty(form, "elements");
        if (fields.length > 64 || Array.from(fields).some(control =>
            forbidden.test(metadata(control)) || unsafeText(metadata(control)) ||
            control.matches("input[type=hidden]") && control.name && !control.matches(":disabled") &&
                hiddenDefault(control) === null)) return false;
        const destination = new URL(formProperty(form, "action"), location.href);
        return ["http:", "https:"].includes(destination.protocol) && destination.origin === location.origin &&
            !destination.username && !destination.password && !unsafeText(destination.href) &&
            formProperty(form, "method").toLowerCase() === "get" &&
            (!formProperty(form, "target") || formProperty(form, "target") === "_self");
    };
    const controls = elements.filter(element => element.matches(
        'button, a[href], input[type=button], input[type=submit], [role=tab], [role=button], [data-tab], [aria-controls]'
    ) && !attempted.has(element)).slice(0, 512);
    const tab = element => {
        const panel = element.getRootNode().getElementById(element.getAttribute("aria-controls") || "");
        return element.getAttribute("role") === "tab" || element.hasAttribute("data-tab") ||
            (panel && element.matches('button, a, [role=button]'));
    };
    const inactive = element => element.getAttribute("aria-expanded") !== "true" &&
        element.getAttribute("aria-selected") !== "true" &&
        element.getAttribute("data-state") !== "active" &&
        !element.classList.contains("active") && !element.classList.contains("is-active");
    const label = element => [element.textContent || "", element.getAttribute("aria-label") || "",
        element.getAttribute("title") || "", element.getAttribute("value") || ""].join(" ").trim();
    const pagination = element => {
        if (tab(element) || element.hasAttribute("aria-current")) return false;
        const text = (element.getAttribute("aria-label") || element.textContent ||
            element.getAttribute("title") || element.getAttribute("value") || "").trim();
        const context = closest(element, 'nav, [role=navigation], [class*=pagination], [class*=pager], [id*=pagination]');
        const pageContext = context && /paginat|pager|pages/i.test([
            context.id, context.className, context.getAttribute("aria-label") || ""
        ].join(" "));
        return /^(?:load|show)\s+more(?:\s+\w+){0,3}$/i.test(text) ||
            /^next\s+(?:page|results)(?:\s+\d+)?$/i.test(text) ||
            /^(?:older|more)\s+(?:posts|results|items|stories)$/i.test(text) ||
            element.rel?.split(/\s+/).includes("next") ||
            (pageContext && /^(?:next|next page|page\s+\d+|\d+)$/i.test(text));
    };
    const keywords = (goal || "").toLowerCase().split(/[^\p{L}\p{N}]+/u)
        .filter(word => word.length > 2 && !["the", "for", "and", "with", "please", "show", "get", "tab", "tabs"].includes(word));
    const matches = element => keywords.some(word => label(element).toLowerCase()
        .split(/[^\p{L}\p{N}]+/u).includes(word));
    const activate = (elements, predicate) => {
        const page = location.href;
        const pending = elements.map(element => ({element, form: formOf(element),
            action: formOf(element) ? formProperty(formOf(element), "action") : null, href: element.getAttribute("href")}));
        const next = () => {
            if (location.href !== page) return;
            const item = pending.shift();
            if (!item) return;
            const {element, form, action, href} = item;
            if (!attempted.has(element) && safe(element) && predicate(element) && formOf(element) === form &&
                (form ? formProperty(form, "action") : null) === action && element.getAttribute("href") === href) {
                attempted.add(element);
                element.click();
            }
            // Dispatch the bounded queue within the caller's 200ms quiet window,
            // including when earlier tabs only reveal local content.
            if (pending.length) setTimeout(next, 50);
        };
        setTimeout(next, 0);
        return { acted: true, reveal: elements.length === 1 && discovery.test(metadata(elements[0])), page };
    };
    const tabs = controls.filter(element => tab(element) && inactive(element) && safe(element));
    const pages = controls.filter(element => pagination(element) && safe(element));
    const matchedTabs = tabs.filter(matches);
    if (!inputOnly && matchedTabs.length) return activate(matchedTabs.slice(0, 3), element => tab(element) && inactive(element));
    if (!inputOnly && /\b(?:load|more|next|paginat\w*)\b/i.test(goal || "") && pages.length)
        return activate([pages.find(matches) || pages[0]], pagination);
    const formShape = form => {
        if (!form) return null;
        const controls = Array.from(formProperty(form, "elements")).filter(control =>
            control.name && (control.matches("input[type=hidden]")
                ? !control.matches(":disabled") && hiddenDefault(control) !== null
                : visible(control)) && !forbidden.test(metadata(control)) && !unsafeText(metadata(control))
        ).map(control => {
            if (control.matches("input[type=hidden]")) {
                return {
                    name: control.name, kind: "hidden", required: false,
                    minLength: null, maxLength: null, values: [hiddenDefault(control)]
                };
            }
            if (control.tagName === "TEXTAREA" || control.tagName === "INPUT" && ["search", "text"].includes(control.type)) {
                return {
                    name: control.name, kind: "string", required: control.required,
                    minLength: control.minLength >= 0 ? control.minLength : null,
                    maxLength: control.maxLength >= 0 ? control.maxLength : null
                };
            }
            if (control.tagName === "SELECT" && control.type === "select-one") {
                if (!publicChoice.test(metadata(control))) return null;
                const options = Array.from(control.options)
                    .filter(option => !option.disabled && !closest(option, "optgroup[disabled]"));
                if (options.length > 64 || options.some(option => !safeChoiceOption(option))) return null;
                const values = options.map(option => option.value);
                return { name: control.name, kind: "enum", required: control.required, values };
            }
            return null;
        }).filter(Boolean);
        if (controls.length === 0 || controls.length > 64 ||
            new Set(controls.map(control => control.name)).size !== controls.length) return null;
        return { destination: formProperty(form, "action"), method: formProperty(form, "method").toUpperCase(), controls };
    };
    const input = !facetsOnly && elements.find(element => searchInput(element) && !attempted.has(element) && safe(element));
    if (input) {
        attempted.add(input);
        const form = input.form || null;
        const destination = form ? formProperty(form, "action") : null;
        const stillSafe = () => (input.form || null) === form && safe(input) &&
            (!form || formProperty(form, "action") === destination);
        const result = { acted: true, page, searchInput: true, destination, form: formShape(form) };
        input.focus();
        if (!stillSafe()) return result;
        // Use the native setter so controlled inputs observe the subsequent event.
        if (input.isContentEditable) input.textContent = term;
        else Object.getOwnPropertyDescriptor(input.tagName === "TEXTAREA" ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype, "value").set.call(input, term);
        input.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
        if (!stillSafe()) return result;
        input.dispatchEvent(new Event("change", { bubbles: true, composed: true }));
        if (stillSafe()) {
            const options = { key: "Enter", code: "Enter", keyCode: 13, which: 13, bubbles: true, cancelable: true, composed: true };
            const enter = input.dispatchEvent(new KeyboardEvent("keydown", options));
            if (stillSafe()) input.dispatchEvent(new KeyboardEvent("keyup", options));
            if (!enter) {
                result.destination = null;
                result.form = null;
            }
            // Synthetic Enter has no browser default action. Submit only a checked
            // GET search form, after returning the destination to the capture loop.
            if (enter && form && stillSafe()) {
                setTimeout(() => {
                    if (stillSafe()) HTMLFormElement.prototype.requestSubmit.call(form);
                }, 0);
            }
        }
        return result;
    }
    const choiceContext = element => {
        const context = closest(element, 'search, [role="search"], [role="listbox"], [role="group"], fieldset');
        return publicChoice.test(metadata(element)) || context &&
            (context.matches('search, [role="search"]') ||
                /search|filter|facet|category|sort|language|format|tag/i.test(metadata(context)));
    };
    const choices = elements.filter(element => !attempted.has(element) &&
        element.matches('select, input[type="checkbox"], input[type="radio"], [role="switch"], [role="option"]') &&
        !formOf(element) && choiceContext(element) && safe(element));
    for (const choice of choices) {
        if (choice.tagName === "SELECT") {
            if (choice.multiple || choice.options.length > 64) continue;
            const options = Array.from(choice.options).filter(option => !option.disabled &&
                !closest(option, "optgroup[disabled]"));
            if (options.some(option => !safeChoiceOption(option))) continue;
            const option = options.find(option => option.value.trim() !== "" && !option.selected);
            if (!option) continue;
            attempted.add(choice);
            Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value").set.call(choice, option.value);
            choice.dispatchEvent(new Event("input", { bubbles: true, composed: true }));
            if (safe(choice) && !formOf(choice) && choiceContext(choice)) choice.dispatchEvent(new Event("change", { bubbles: true, composed: true }));
        } else {
            if (choice.checked || choice.getAttribute("aria-checked") === "true" || choice.getAttribute("aria-selected") === "true" ||
                typeof choice.click !== "function") continue;
            attempted.add(choice);
            choice.click();
        }
        return { acted: true, page };
    }
    if (inputOnly) return { acted: false };
    const button = controls
        .find(element => typeof element.click === "function" &&
            (["button", "submit"].includes(element.type) || element.matches('[role="button"]')) &&
            discovery.test(metadata(element)) && element.getAttribute("aria-expanded") !== "true" && safe(element) &&
            !(element.matches('[role="button"]') && !element.matches("button, input") &&
                element.getAttribute("type")?.toLowerCase() === "submit") &&
            (!formOf(element) || !element.hasAttribute("formaction")));
    if (button) {
        attempted.add(button);
        const form = formOf(button);
        const destination = form ? formProperty(form, "action") : null;
        setTimeout(() => { if (location.href === page && safe(button)) button.click(); }, 0);
        return { acted: true, page, reveal: !form, destination, form: formShape(form) };
    }
    if (tabs.length) return activate(tabs.slice(0, 3), element => tab(element) && inactive(element));
    if (pages.length) return activate([pages[0]], pagination);
    return { acted: false };
}
