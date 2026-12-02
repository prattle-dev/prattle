import { BRAND, CLI } from '../brand.ts';

/**
 * One-click links that add the MCP server `name` at `url` to a client, each in the format its docs give:
 * claude.com/docs/connectors/building/directory-vs-custom, cursor.com/docs/mcp/install-links,
 * code.visualstudio.com/api/extension-guides/ai/mcp and kiro.dev/docs/mcp/share.
 */
export function installLinks(name: string, url: string) {
  const q = encodeURIComponent;
  return {
    claude: `https://claude.ai/customize/connectors?modal=add-custom-connector&connectorName=${q(name.replace(CLI, BRAND))}&connectorUrl=${q(url)}`,
    cursor: `cursor://anysphere.cursor-deeplink/mcp/install?name=${q(name)}&config=${q(btoa(JSON.stringify({ url })))}`,
    vscode: `vscode:mcp/install?${q(JSON.stringify({ name, type: 'http', url }))}`,
    kiro: `https://kiro.dev/launch/mcp/add?name=${q(name)}&config=${q(JSON.stringify({ url, disabled: false, autoApprove: [] }))}`,
  };
}
