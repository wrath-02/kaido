import { REPOSITORY } from "../lib/releases";

// Shown on the home page, and given to search engines as structured data.
export const faq = [
  {
    question: "What does it cost?",
    answer: `Kaido is free. You need a Claude account.`,
  },
  {
    question: "What else do I need?",
    answer: `<a href="https://code.claude.com/docs">Claude Code</a> for completions and side chats, and the <a href="https://cli.github.com">GitHub CLI</a> for pull requests. Jira needs an API token from Atlassian, and the full Spotify player needs Premium and your own Client ID. Kaido shows the steps.`,
  },
  {
    question: "Can I keep Zed installed?",
    answer: `Yes. Kaido has its own settings. On a Mac, the two share their extensions and language tools.`,
  },
  {
    question: "Can I use my VS Code extensions?",
    answer: `Color themes, yes: Kaido finds and installs them from Open VSX. Other VS Code extensions don’t run in Kaido. It uses the extensions made for Zed.`,
  },
  {
    question: "Does Kaido track me?",
    answer: `No. Kaido sends no usage data and no crash reports. What you send to Claude goes to Anthropic, as it does in Claude Code.`,
  },
  {
    question: "Can I create pull requests?",
    answer: `Kaido opens the browser for new pull requests and Jira issues. You can also ask Claude to do it.`,
  },
  {
    question: "Does it update itself?",
    answer: `From version 0.9.0, Kaido checks for a new version once a day and opens a window with what’s new. On a Mac, one click installs it. On Windows, the window takes you to the download. You can turn the check off in the settings.`,
  },
  {
    question: "Can I read the code?",
    answer: `Yes, it’s <a href="${REPOSITORY}">on GitHub</a>, mostly under the GPL like Zed.`,
  },
];
