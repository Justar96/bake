//! Skill blocks the session expands at the start of a user message.

use bake_tui_view::transcript::InvokedSkill;

/// Reads the leading envelopes from Bake's explicit skill expansion. The
/// first text after that run of envelopes belongs to the user's prompt.
pub(super) fn split_invocations(mut text: &str) -> Option<(Vec<InvokedSkill>, &str)> {
    let mut skills = Vec::new();
    while let Some((skill, rest)) = invocation(text) {
        skills.push(skill);
        text = rest;
    }
    (!skills.is_empty()).then_some((skills, text))
}

fn invocation(text: &str) -> Option<(InvokedSkill, &str)> {
    let (header, rest) = text.strip_prefix("<skill name=\"")?.split_once('\n')?;
    let (name, location) = header.strip_suffix("\">")?.split_once("\" location=\"")?;
    let (reference, body) = rest
        .strip_prefix("References are relative to ")?
        .split_once(".\n\n")?;
    if name.is_empty() || location.is_empty() || reference.contains('\n') {
        return None;
    }

    const CLOSE: &str = "\n</skill>";
    let (instructions, tail) = body.match_indices(CLOSE).find_map(|(index, _)| {
        let tail = &body[index + CLOSE.len()..];
        let prompt = if tail.is_empty() {
            tail
        } else {
            tail.strip_prefix("\n\n")?
        };
        Some((&body[..index], prompt))
    })?;
    Some((
        InvokedSkill {
            name: name.to_owned(),
            location: location.to_owned(),
            instructions: instructions.to_owned(),
        },
        tail,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REVIEW: &str = "<skill name=\"review\" location=\"/notes/review/SKILL.md\">\nReferences are relative to /notes/review.\n\nReview the diff.\n</skill>";

    #[test]
    fn only_leading_complete_skill_wrappers_are_recognized() {
        for plain in [
            format!("Here is a sample wrapper:\n\n{REVIEW}"),
            REVIEW.replace(" location=", " path="),
            REVIEW.replace("References are relative to ", "References under "),
            REVIEW.replace("\n</skill>", ""),
            format!("{REVIEW}\nPartial separator"),
        ] {
            assert_eq!(split_invocations(&plain), None, "{plain:?}");
        }

        let trailing = "<skill name=\"incomplete\"";
        let expanded = format!("{REVIEW}\n\n{trailing}");
        let (skills, prompt) = split_invocations(&expanded).expect("complete leading block");
        assert_eq!(skills.len(), 1);
        assert_eq!(prompt, trailing);
    }

    #[test]
    fn a_close_tag_inside_an_instruction_line_remains_in_the_body() {
        let instructions = "Example:\n```xml\n</skill>\n```";
        let expanded = REVIEW.replace("Review the diff.", instructions);
        let (skills, prompt) = split_invocations(&expanded).expect("complete skill");
        assert_eq!(skills[0].instructions, instructions);
        assert_eq!(prompt, "");
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(96))]

        #[test]
        fn splitting_leading_skill_wrappers_preserves_all_body_and_prompt_bytes(
            bodies in proptest::collection::vec("[^<>]{0,120}", 1..6),
            prompt in "[\\s\\S]{0,160}",
        ) {
            let mut expected = Vec::new();
            let mut input = String::new();
            for (index, body) in bodies.into_iter().enumerate() {
                let name = format!("skill-{index}");
                let base = format!("/work/skills/{name}");
                let location = format!("{base}/SKILL.md");
                input.push_str(&format!(
                    "<skill name=\"{name}\" location=\"{location}\">\nReferences are relative to {base}.\n\n{body}\n</skill>\n\n"
                ));
                expected.push(InvokedSkill { name, location, instructions: body });
            }
            input.push_str(&prompt);
            let (actual, trailing) = split_invocations(&input).expect("well-formed wrappers");
            proptest::prop_assert_eq!(actual, expected);
            proptest::prop_assert_eq!(trailing, prompt.as_str());
        }
    }
}
