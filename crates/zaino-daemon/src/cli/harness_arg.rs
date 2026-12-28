use super::{Harness, ValueEnum};
#[derive(Debug, Clone, Copy)]
pub(super) struct HarnessArg(pub(super) Harness);

impl ValueEnum for HarnessArg {
    fn value_variants<'a>() -> &'a [Self] {
        const VARIANTS: [HarnessArg; Harness::ALL.len()] = {
            let mut variants = [HarnessArg(Harness::ALL[0]); Harness::ALL.len()];
            let mut index = 0;
            while index < variants.len() {
                variants[index] = HarnessArg(Harness::ALL[index]);
                index += 1;
            }
            variants
        };
        &VARIANTS
    }

    fn to_possible_value(&self) -> Option<clap::builder::PossibleValue> {
        Some(clap::builder::PossibleValue::new(self.0.as_str()))
    }
}
