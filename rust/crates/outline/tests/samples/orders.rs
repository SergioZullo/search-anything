//! Orders.
use std::collections::HashMap;
use std::fmt::{self, Display};

/// A parcel on its way.
#[derive(Debug, Clone)]
pub struct Parcel<T> {
    id: T,
}

pub struct Wrapper(u8);

/// Anything that can be priced.
pub trait Priced: Display + Send {
    /// The price in cents.
    fn price(&self) -> u64;

    fn name(&self) -> String {
        String::new()
    }
}

impl<T: Clone> Parcel<T> {
    /// Makes one.
    pub fn new(id: T) -> Self {
        Parcel { id }
    }

    const LIMIT: u8 = 3;
}

impl<T> Priced for Parcel<T>
where
    T: Display,
{
    fn price(&self) -> u64 {
        1
    }
}

pub enum State {
    Pending,
    Paid(u64),
}

pub mod billing {
    /// Adds tax.
    pub async fn with_tax(x: u64) -> u64 {
        x
    }
}

macro_rules! twice {
    ($x:expr) => {
        $x * 2
    };
}

pub const MAX: usize = 10;
static NAME: &str = "orders";
type Table = HashMap<String, u64>;
