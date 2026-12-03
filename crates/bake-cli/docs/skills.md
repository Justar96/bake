# Skills

A skill is a Markdown file of instructions for one kind of task, in the Agent Skills format. bake lists each skill's name, description, and file in the system prompt, and the model reads a skill's file when a task matches its description.

## Where they are found

bake reads skills from these places, in this order, and keeps the first skill of each name:

1. `.agents/skills` in the session's working directory and in each parent up to the root of its git repository, or up to the filesystem root outside a repository, nearest first;
2. `~/.agents/skills` in your home directory;
3. each `--skill <path>`, a skill file or a directory, in the order given.

In a skills directory, each directory that holds a `SKILL.md` is one skill, and the search does not go further into it. Other `.md` files are skills too when their frontmatter has a description: in a `.agents/skills` directory those in its subdirectories, and in a `--skill` directory those directly in it. Hidden entries and `node_modules` are skipped, and `.gitignore`, `.ignore`, and `.fdignore` files inside a skills directory apply below them.

`-ns`, `--no-skills` skips the `.agents/skills` directories; skills given with `--skill` still load.

## The skill file

A skill file starts with YAML frontmatter:

```markdown
---
name: release-notes
description: Write release notes from the commits since the last tag.
---

Read the changelog first, then …
```

- `description` is required; a file without one is not loaded.
- `name` defaults to the name of the directory holding the file. The format allows lowercase letters, digits, and single hyphens, up to 64 characters.
- `disable-model-invocation: true` leaves the skill out of the system prompt, so it runs only when a prompt asks for it by name.

## The list in the system prompt

Every session pays for the list of skills in each request, so it has a budget: `skills.listingTokens` in `settings.json`, an estimate of 4000 tokens when unset (`bake docs settings`). The budget covers the whole section: its opening lines and each skill's name and location as well as its description, so with many skills, or long locations, less of it is left for descriptions. A list within the budget carries every description whole. A longer list shortens the longest descriptions first, all to the same length, cut after a word and ending in `…`, but never below 120 characters; a description of 120 characters or fewer is never cut. When that is still too long, the skills at the end of the list, the ones given with `--skill` first and then your own, lose their description one by one and are listed by name and file only. Every skill is always listed, even when names and files alone exceed the budget. A shortened list says so in its opening lines, and the model can read the whole description in the skill's file.

So put what matters first in a description: what the skill is for and when to use it, in its first 120 characters. Details after that may not reach the model when you have many skills.

A relative path in a skill file is taken from the skill's directory. A skill file larger than 1 MiB is skipped. bake does not report skills it skips in print mode, so check a skill's frontmatter when it does not appear.

## Running a skill by name

A prompt that starts with `/skill:<name>` sends that skill's instructions, without the frontmatter, followed by the rest of the prompt:

```sh
bake -p "/skill:release-notes for v0.4.0"
```

In an interactive session, the slash menu lists every loaded skill as `/skill:<name>` after the built-in commands, with its description. You can filter by `/skill:<name>` or fuzzy-match by the skill's bare name (for example `/rev`, `/rvw`, or `/review` finds `/skill:review`); choosing a skill with Enter or Tab fills `/skill:<name> ` in the draft ready for arguments. Submitting `/<name> [args]` directly also runs the skill as `/skill:<name> [args]` when `<name>` matches a loaded skill and is not a built-in command or prompt template.

In the interactive composer, type `$` at the start of a word to list skills. Use the arrow keys to choose a skill and Tab to insert its name where you are typing. For example, typing `check $rvw` and pressing Tab can fill in `check $review `. Enter sends the draft. In ordinary prompts, each distinct `$name` separated by whitespace loads the matching skill once, in mention order. Unknown names stay in the text. Inside a quoted file mention such as `@"my $review notes.md"`, the dollar sign is part of the path.

The transcript shows your request followed by a `✓ Loaded skill $name` action for each skill included in the turn. Press Ctrl+O to see its file path and the instructions sent with that request. Press Ctrl+O again to collapse the cards. Resumed sessions show the instructions saved with the turn.

A name that matches no loaded skill sends the prompt as written.
