// Inspect structure only: never populate, focus, click, or submit a control.
() => Array.from(document.forms).slice(0, 16).flatMap(form => {
    // Native getters also work when a named field shadows form.action/elements.
    const property = name => Object.getOwnPropertyDescriptor(HTMLFormElement.prototype, name).get.call(form);
    const action = new URL(property("action"), location.href);
    const encoding = property("enctype").toLowerCase();
    if (property("method").toLowerCase() !== "post" || action.origin !== location.origin ||
        !["http:", "https:"].includes(action.protocol) || action.username || action.password ||
        !["application/x-www-form-urlencoded", "multipart/form-data"].includes(encoding)) return [];
    const controls = Array.from(property("elements"));
    if (controls.length > 128 || controls.some(c => c.type === "password")) return [];
    const fields = Object.create(null);
    const constraints = [];
    for (const control of controls) {
        if (!control.matches("input, select, textarea") || control.form !== form ||
            !control.name || control.matches(":disabled") ||
            ["submit", "button", "reset", "image"].includes(control.type)) continue;
        if (control.name.length > 256) return [];
        const attribute = name => control.getAttribute(name);
        const values = control.tagName === "SELECT" ? Array.from(control.options)
            .filter(option => !option.disabled && !option.closest("optgroup[disabled]"))
            .map(option => option.value) : null;
        if (values && (values.length > 64 || values.some(value => value.length > 256))) return [];
        const constraint = {
            name: control.name, type: control.type,
            kind: values ? "enum" : control.type === "file" ? "file" : "string",
            required: control.required, multiple: !!control.multiple,
            pattern: attribute("pattern"), min: attribute("min"), max: attribute("max"),
            minLength: control.minLength >= 0 ? control.minLength : null,
            maxLength: control.maxLength >= 0 ? control.maxLength : null,
            values
        };
        if ([constraint.pattern, constraint.min, constraint.max].some(value => value && value.length > 1024)) return [];
        constraints.push(constraint);
        // Keep names/types, never live values or hidden credential defaults.
        const value = control.multiple ? [""] : "";
        if (Object.hasOwn(fields, control.name)) {
            fields[control.name] = [fields[control.name]].flat().concat(value);
        } else fields[control.name] = value;
    }
    return Object.keys(fields).length ? [{url: action.href, encoding, fields, controls: constraints}] : [];
})
