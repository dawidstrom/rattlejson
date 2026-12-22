/// The open containers, as one bit each: whether it is an object.
///
/// The innermost 64 are in a register, so most documents never touch the heap for this.
pub(crate) struct Stack {
    depth: usize,
    /// The innermost container is the lowest bit. It is 0 when nothing is open.
    bits: u64,
    /// Full words of the containers further out.
    outer: Vec<u64>,
}

impl Stack {
    pub fn new() -> Stack {
        Stack { depth: 0, bits: 0, outer: Vec::new() }
    }

    pub fn depth(&self) -> usize {
        self.depth
    }

    /// Whether the innermost container is an object.
    pub fn in_object(&self) -> bool {
        self.bits & 1 == 1
    }

    #[inline(always)]
    pub fn push(&mut self, object: bool) {
        if self.depth & 63 == 0 && self.depth > 0 {
            self.save();
        }
        self.bits = self.bits << 1 | object as u64;
        self.depth += 1;
    }

    /// Closes the innermost container. One has to be open.
    #[inline(always)]
    pub fn pop(&mut self) {
        self.depth -= 1;
        self.bits >>= 1;
        if self.depth & 63 == 0 && self.depth > 0 {
            self.restore();
        }
    }

    // These are rare, and out of the way of the hot code.
    #[cold]
    #[inline(never)]
    fn save(&mut self) {
        self.outer.push(self.bits);
    }

    #[cold]
    #[inline(never)]
    fn restore(&mut self) {
        self.bits = self.outer.pop().unwrap_or(0);
    }
}
