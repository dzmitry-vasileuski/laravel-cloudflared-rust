pub(crate) fn parse(allow: &[String]) -> laravel::Result<Vec<String>> {
    let mut allowed = Vec::new();
    for rule in allow.iter().flat_map(|rules| rules.split(',')).map(str::trim) {
        if rule.is_empty() || allowed.iter().any(|known| known == rule) {
            continue;
        }
        if !is_valid(rule) {
            return Err(laravel::Error::msg(format!(
                "`{rule}` isn't an email; pass an address such as `you@example.com`, or `*@example.com` for a whole domain"
            )));
        }
        allowed.push(rule.to_owned());
    }
    Ok(allowed)
}

fn is_valid(rule: &str) -> bool {
    let Some((name, domain)) = rule.split_once('@') else {
        return false;
    };
    let plain = |part: &str| !part.is_empty() && !part.contains(|c: char| c.is_whitespace() || matches!(c, '@' | '*'));
    let labels = || domain.split('.').all(|label| !label.is_empty());
    (name == "*" || plain(name)) && plain(domain) && domain.contains('.') && labels()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rules(allow: &[&str]) -> laravel::Result<Vec<String>> {
        parse(&allow.iter().map(|rule| (*rule).to_owned()).collect::<Vec<_>>())
    }

    #[test]
    fn emails_are_split_on_commas_and_listed_once() {
        assert_eq!(
            rules(&["a@x.com, *@acme.com", "a@x.com", ""]).ok(),
            Some(vec!["a@x.com".to_owned(), "*@acme.com".to_owned()])
        );
    }

    #[test]
    fn only_addresses_and_whole_domain_wildcards_are_accepted() {
        for rejected in [
            "acme.com",
            "@acme.com",
            "*.acme.com",
            "a@*.com",
            "a b@x.com",
            "a@x",
            "a@x..com",
            "a*@x.com",
        ] {
            let error = rules(&[rejected]).expect_err(rejected).to_string();

            assert!(error.contains("isn't an email"), "{error}");
        }
    }
}
