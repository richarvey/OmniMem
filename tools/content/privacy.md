---
path: /privacy/
title: Privacy policy | OmniMem
description: What OmniMem, its Claude Code plugin and omnimem.org do with your data. OmniMem runs on your own machine, and your memories never come to us.
crumb: Privacy
eyebrow: Privacy policy
published: 2026-11-30
updated: 2026-11-30
---
# Privacy policy

OmniMem is software you run yourself. Your memories are kept in a file on your own machine, and they never come to us. We have no accounts, no telemetry and no copy of anything you store.

That's the short version. The rest of this page says exactly what the software, the Claude Code plugin and this website each do, so you can check it rather than take our word for it. The code is [open source](https://github.com/richarvey/OmniMem) under the MIT licence.

"We" is SquareCows Ltd, the company behind OmniMem.

## The software

OmniMem keeps everything in its own data folder on the machine it runs on: the database of memories, your reading list, your backups and your settings. Text is turned into vectors by a model that runs locally, so storing and searching a memory involves nobody else.

It makes these connections to the outside, and no others:

- **The embedding model, once.** The first start downloads the model (about 90 MB) from Hugging Face, which sees your IP address as any download does. `HF_HUB_OFFLINE` stops it if you've put the model there yourself.
- **The update check.** A little after it starts and every 12 hours, OmniMem asks our code server, code.squarecows.com, what the newest release is. The request carries OmniMem's name and version as its user agent and nothing else about you or your install. Like any web request it arrives from your IP address. `UPDATE_CHECK=false` switches it off.
- **The feeds you add.** If you give it RSS feeds, it fetches them on a schedule, from whoever publishes them.
- **Anthropic, only if you give it a key.** With an Anthropic API key, OmniMem sends the text of memories and articles to Anthropic's API for fact extraction, query expansion, contradiction checks and feed summaries. That happens under your own Anthropic account and [Anthropic's terms](https://www.anthropic.com/legal). Without a key, none of your text leaves the machine.

OmniMem has no analytics, no crash reporting and no usage statistics. We can't see how many people run it, let alone what they store.

Anyone you let connect to your OmniMem (an AI agent, another of your machines) can read and write its memories. Who that is, and how they sign in, is yours to decide.

## The Claude Code plugin

The plugin adds one thing to Claude Code: the address of your own OmniMem, which is `http://127.0.0.1:8765/mcp` unless you set `OMNIMEM_MCP_URL`. Claude Code then talks to that server directly. The plugin has no code of its own, sends nothing to us and connects to nothing else.

What your AI agent does with a memory once it has read it is between you and whoever provides the agent.

## This website

omnimem.org is a static site served by Cloudflare. It has no accounts, no forms and no cookies of ours.

We use Cloudflare Web Analytics to see which pages get read. It counts visits without cookies and without following you from one site to another, and Cloudflare, as the host, handles your IP address to serve the page. [Cloudflare's privacy policy](https://www.cloudflare.com/privacypolicy/) covers what it does with that.

Downloads come from GitHub and Docker Hub, the source and the issue tracker are on GitHub, and sponsorship goes through GitHub Sponsors. Each of those has its own policy, and anything you post in an issue or a discussion there is public.

## If you write to us

If you email us, we keep the message and your address for as long as it takes to deal with it and to have a record of what was said. We don't add you to a list and we don't pass it on.

## Your rights

Under UK and EU data protection law you can ask what personal data we hold about you, and have it corrected or deleted. Since we don't collect any through the software, in practice that means an email you've sent us. You can also complain to the Information Commissioner's Office, or the regulator where you live.

For anything on this page, write to [security@omnimem.org](mailto:security@omnimem.org).

## Changes

A hosted version of OmniMem is planned. It isn't available yet, and this page will say what it does with your data before it is. When this page changes, the date below changes with it, and the [history of the file](https://github.com/richarvey/OmniMem/commits/pages/tools/content/privacy.md) shows what moved.
