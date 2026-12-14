// A fresh realm per script. Nothing native is installed on globalThis.
(specs, outputLimit) => {
    const queue = [], output = [];
    let size = 0;
    const tools = Object.create(null);
    const ALL_TOOLS = specs.map(({name, description = ''}) => ({name, description}));
    for (const {name} of specs) {
        tools[name] = (args = {}) => new Promise((resolve, reject) => {
            queue.push({request: JSON.stringify({name, args}), resolve, reject});
        });
    }
    function searchTools(query, {limit = 8} = {}) {
        const words = query.toLowerCase().split(/\s+/).filter(Boolean);
        return ALL_TOOLS.map(tool => {
            const name = tool.name.toLowerCase(), desc = tool.description.toLowerCase();
            return {tool, score: words.reduce((n,w) => n + (name.includes(w) ? 3 : desc.includes(w) ? 1 : 0), 0)};
        }).filter(x => x.score || !words.length).sort((a,b) => b.score - a.score)
            .slice(0, limit).map(x => x.tool);
    }
    const format = v => typeof v === 'string' ? v : JSON.stringify(v) ?? String(v);
    function text(value) {
        const s = format(value);
        size += s.length + 1;
        if (size > outputLimit) throw new Error('Output too large; filter or summarize before returning');
        output.push(s);
    }
    const log = (...args) => text(args.map(format).join(' '));
    Object.assign(globalThis, {tools, ALL_TOOLS, searchTools, text,
        describeTool: name => specs.find(t => t.name === name),
        console: {log, info: log, warn: log, error: log, debug: log}});
    return {
        next: () => queue[0]?.request,
        resolve: value => queue.shift().resolve(value),
        reject: reason => queue.shift().reject(new Error(reason)),
        finish(value) {
            if (value !== undefined) text(value);
            return output.join('\n');
        }
    };
}
