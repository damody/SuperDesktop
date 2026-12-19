use shell_provider_protocol::{
    CommandDescriptor, CommandId, CommandRisk, SearchCategory, SearchResult,
};

pub(crate) const COPY_CALCULATION_COMMAND: &str = "launcher:copy-calculation";

pub(crate) fn calculation_result(query: &str) -> Option<SearchResult> {
    let expression = query.trim().strip_prefix('=')?;
    if expression.len() > 128 {
        return None;
    }
    let mut parser = Parser {
        remaining: expression,
    };
    let value = parser.expression()?;
    if !parser.remaining.trim().is_empty() || !value.is_finite() {
        return None;
    }
    // Display fifteen significant digits so ordinary floating-point rounding
    // artifacts do not appear when copying results such as 0.1 + 0.2.
    let rounded = format!("{value:.14e}")
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
        .unwrap_or(value);
    let title = if rounded == 0.0 {
        "0".into()
    } else if rounded.abs() >= 1e15 || rounded.abs() < 1e-6 {
        format!("{rounded:e}")
    } else {
        rounded.to_string()
    };
    Some(SearchResult {
        id: COPY_CALCULATION_COMMAND.into(),
        title: title.clone(),
        subtitle: Some(expression.trim().into()),
        category: SearchCategory::Command,
        score_milli: 1000,
        activation: CommandDescriptor {
            id: CommandId(COPY_CALCULATION_COMMAND.into()),
            label: title,
            enabled: true,
            risk: CommandRisk::Normal,
            children: Vec::new(),
        },
    })
}

struct Parser<'a> {
    remaining: &'a str,
}

impl Parser<'_> {
    fn expression(&mut self) -> Option<f64> {
        let mut value = self.term()?;
        loop {
            if self.take('+') {
                value += self.term()?;
            } else if self.take('-') {
                value -= self.term()?;
            } else {
                return Some(value);
            }
        }
    }

    fn term(&mut self) -> Option<f64> {
        let mut value = self.factor()?;
        loop {
            if self.take('*') {
                value *= self.factor()?;
            } else if self.take('/') {
                let divisor = self.factor()?;
                if divisor == 0.0 {
                    return None;
                }
                value /= divisor;
            } else {
                return Some(value);
            }
        }
    }

    fn factor(&mut self) -> Option<f64> {
        if self.take('-') {
            return self.factor().map(|value| -value);
        }
        if self.take('+') {
            return self.factor();
        }
        if self.take('(') {
            let value = self.expression()?;
            return self.take(')').then_some(value);
        }
        let length = self
            .remaining
            .bytes()
            .take_while(|byte| byte.is_ascii_digit() || *byte == b'.')
            .count();
        let (number, rest) = self.remaining.split_at(length);
        self.remaining = rest;
        number.parse().ok()
    }

    fn take(&mut self, character: char) -> bool {
        self.remaining = self.remaining.trim_start();
        let Some(rest) = self.remaining.strip_prefix(character) else {
            return false;
        };
        self.remaining = rest;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_calculations_support_precedence_decimal_values_and_parentheses() {
        for (query, expected) in [
            ("=2 + 3 * 4", "14"),
            (" = -(2 + 3) / +2 ", "-2.5"),
            ("=0.1 + .2", "0.3"),
            ("= 8 / 2 / 2", "2"),
            ("=-0", "0"),
        ] {
            let result = calculation_result(query).unwrap();
            assert_eq!(result.title, expected);
            assert_eq!(result.activation.id.0, COPY_CALCULATION_COMMAND);
        }
    }

    #[test]
    fn rejects_invalid_or_unbounded_expressions() {
        for query in ["2+3", "=2/0", "=(-1", "=1.2.3", "=2 3", "=sin(1)", "=2+"] {
            assert!(calculation_result(query).is_none(), "{query}");
        }
        assert!(calculation_result(&format!("={}", "-".repeat(129))).is_none());
    }
}
