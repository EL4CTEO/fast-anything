import type { McpServer } from '@modelcontextprotocol/sdk/server/mcp.js';
import { readFile } from 'node:fs/promises';
import { skillTopics } from './coach.js';

// Only shipped, explicitly registered guides. Neither the client's URI nor the
// inspected project's path ever participates in filesystem resolution.
export function registerSkills(server: McpServer) {
  const mimeType = 'text/markdown';
  for (const [skill, topics] of Object.entries(skillTopics)) {
    const base = 'fast-anything://skills/' + skill + '/';
    for (const file of ['SKILL.md', ...topics.map((t) => 'references/' + t + '.md')]) {
      const uri = base + file;
      const source = new URL('../skills/' + skill + '/' + file, import.meta.url);
      const name = file === 'SKILL.md' ? skill : skill + '/' + file.slice('references/'.length, -3);
      server.registerResource(name, uri, { mimeType }, async () => ({
        contents: [{ uri, mimeType, text: await readFile(source, 'utf8') }],
      }));
    }
  }
}
