//! Optional numeric shortcuts for Switch test profiles. Each destination
//! belongs to one local save and goes through the normal /tp permission check.

pub(crate) fn expand(
    message: &str,
    save: &str,
    lookup: impl FnOnce(&str) -> Option<String>,
) -> Option<String> {
    let digit = message.strip_prefix('/').unwrap_or(message);
    if !matches!(digit.as_bytes(), [b'0'..=b'9']) {
        return None;
    }
    let entry = lookup(&format!("HORIZON_NX_TP_{digit}"))?;
    let coords = entry.strip_prefix(save)?.strip_prefix(' ')?;
    let mut parts = coords.split_ascii_whitespace();
    let (x, y, z) = (parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some()
        || ![x, y, z]
            .iter()
            .all(|v| v.parse::<f64>().is_ok_and(f64::is_finite))
    {
        return None;
    }
    Some(format!("/tp @s {x} {y} {z}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_digit_with_or_without_a_slash_targets_only_the_configured_save() {
        let lookup = |key: &str| match key {
            "HORIZON_NX_TP_1" => Some("City 1537.5 82 1027.5".to_owned()),
            "HORIZON_NX_TP_2" => Some("City 1529.5 -37 1016.5".to_owned()),
            "HORIZON_NX_TP_3" => Some("City 0 0 0 extra".to_owned()),
            "HORIZON_NX_TP_4" => Some("City 1 NaN 3".to_owned()),
            _ => None,
        };
        let in_city = |message| expand(message, "City", lookup);
        assert_eq!(in_city("1").as_deref(), Some("/tp @s 1537.5 82 1027.5"));
        assert_eq!(in_city("/2").as_deref(), Some("/tp @s 1529.5 -37 1016.5"));
        assert_eq!(expand("1", "Other", lookup), None);
        for message in [
            "",
            "/",
            "//1",
            "11",
            "1 hi",
            "/1 2",
            "/tp @s 0 0 0",
            "3",
            "4",
            "/9",
        ] {
            assert_eq!(in_city(message), None, "{message}");
        }
    }
}
