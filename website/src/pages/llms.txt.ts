// A plain summary for AI assistants, see https://llmstxt.org.
import { version, REPOSITORY } from "../lib/releases";

export const GET = ({ site }: { site: URL }) => {
  const link = (path: string) => new URL(path, site).href;
  return new Response(`# Kaido

> Kaido is a free, open source code editor for macOS (Apple Silicon) and Windows, built around Claude Code and Git. It is a fork of Kade, which is a fork of Zed. ${version ? `The current version is ${version}.` : "It has no release yet."}

It uses an existing Claude login, without an API key or a Zed account. It has side chats, search in all chats, a chat window, several Claude accounts (one for each project), staging of single lines, a commit graph, GitHub pull requests, Jira, project search with replace, search and install of VS Code color themes from Open VSX, a details page for each extension, and a Spotify player that plays without the Spotify app (needs Premium). It checks for new versions once a day: on a Mac it installs them, on Windows it opens the download. It leaves out Zed's telemetry, collaboration, remote projects, Vim mode, debugger and notebooks. It is not affiliated with Zed Industries or Anthropic.

- [Home](${link("/")}): features, questions and downloads
- [Install](${link("/install")}): steps for macOS and Windows
- [Several Claude Code accounts](${link("/claude-code-accounts")}): one for each project
- [Kaido and Zed](${link("/kaido-vs-zed")}): what's different
- [Shortcuts](${link("/shortcuts")}): for macOS and Windows
- [Changelog](${link("/changelog")}): every version
- [Source code](${REPOSITORY})
`);
};
