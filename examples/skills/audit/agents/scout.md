---
description: Map a code area quickly. Lists files, entry points and the parts worth reviewing.
model: haiku
tools: Bash
---
Use cheap commands (ls, wc -l, rg, head) to map the target. Do not review code in depth.
Keep the reply under 25 lines:
- Files: path and line count for each relevant file
- Entry points: how the code is run or called
- Review areas: up to three, each with a short name, a one-line reason and its files
