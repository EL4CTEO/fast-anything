// Deliberately small JSON subset. Rust's Debug format is neither JSON nor
// lossless for every supported value, and the target may have no Cargo.toml.
export const encoder = String.raw`
    const SAFE: i64 = 9007199254740991;
    const MAX_INPUT: usize = 2<<20;

    pub(super) struct Output { text: String, input: bool, limit: usize }
    impl Output {
        fn push(&mut self, s: &str) -> Option<()> {
            if self.text.len() + s.len() > self.limit { return None }
            self.text.push_str(s);
            Some(())
        }
        fn number(&mut self, value: &str, safe: bool) -> Option<()> {
            if safe { return self.push(value) }
            if self.input { return None }
            self.push("\"")?;
            self.push(value)?;
            self.push("\"")
        }
    }

    pub(super) trait Put { fn put(&self, out: &mut Output) -> Option<()>; }
    fn try_encode<T: Put + ?Sized>(value: &T, input: bool, limit: usize) -> Result<String, usize> {
        let mut out = Output { text: String::new(), input, limit };
        match value.put(&mut out) {
            Some(()) => Ok(out.text),
            None => Err(out.text.len().max(1)),
        }
    }
    fn encode<T: Put + ?Sized>(value: &T, input: bool) -> Option<String> {
        try_encode(value,input,if input { MAX_INPUT } else { 32<<20 }).ok()
    }

    macro_rules! integers {
        ($($ty:ty),*) => { $(impl Put for $ty {
            fn put(&self, out: &mut Output) -> Option<()> {
                let safe = ::std::convert::TryInto::<i64>::try_into(*self)
                    .map(|n| (-SAFE..=SAFE).contains(&n)).unwrap_or(false);
                out.number(&self.to_string(),safe)
            }
        })* };
    }
    integers!(i8,i16,i32,i64,i128,isize,u8,u16,u32,u64,u128,usize);
    impl Put for f64 {
        fn put(&self, out: &mut Output) -> Option<()> {
            if !self.is_finite() { return None }
            out.number(&self.to_string(),self.abs()<=SAFE as f64)
        }
    }
    // The shortest text that reads back as the same f32, not its f64 expansion.
    impl Put for f32 {
        fn put(&self, out: &mut Output) -> Option<()> {
            if !self.is_finite() { return None }
            out.number(&self.to_string(),(*self as f64).abs()<=SAFE as f64)
        }
    }
    impl Put for bool {
        fn put(&self, out: &mut Output) -> Option<()> { out.push(if *self {"true"} else {"false"}) }
    }
    impl Put for () {
        fn put(&self, out: &mut Output) -> Option<()> { out.push("null") }
    }
    impl Put for str {
        fn put(&self, out: &mut Output) -> Option<()> {
            out.push("\"")?;
            for ch in self.chars() {
                match ch {
                    '"' => out.push("\\\"")?,
                    '\\' => out.push("\\\\")?,
                    '\0'..='\x1f' => out.push(&format!("\\u{:04x}", ch as u32))?,
                    _ => out.push(ch.encode_utf8(&mut [0;4]))?,
                }
            }
            out.push("\"")
        }
    }
    impl Put for String {
        fn put(&self, out: &mut Output) -> Option<()> { self.as_str().put(out) }
    }
    impl<T: Put + ?Sized> Put for &T {
        fn put(&self, out: &mut Output) -> Option<()> { T::put(*self,out) }
    }
    impl<T: Put + ?Sized> Put for &mut T {
        fn put(&self, out: &mut Output) -> Option<()> { T::put(*self,out) }
    }
    impl<T: Put> Put for [T] {
        fn put(&self, out: &mut Output) -> Option<()> {
            if self.len()>300000 { return None }
            out.push("[")?;
            for (i,item) in self.iter().enumerate() {
                if i>0 { out.push(",")?; }
                item.put(out)?;
            }
            out.push("]")
        }
    }
    impl<T: Put> Put for Vec<T> {
        fn put(&self, out: &mut Output) -> Option<()> { self.as_slice().put(out) }
    }
    impl<T: Put,const N:usize> Put for [T;N] {
        fn put(&self, out: &mut Output) -> Option<()> { self.as_slice().put(out) }
    }
    impl<T: Put> Put for Option<T> {
        fn put(&self, out: &mut Output) -> Option<()> {
            match self { Some(value) => value.put(out), None => out.push("null") }
        }
    }
    impl<T: Put,E: Put> Put for Result<T,E> {
        fn put(&self, out: &mut Output) -> Option<()> {
            match self {
                Ok(value) => { out.push("{\"Ok\":")?; value.put(out)?; }
                Err(error) => { out.push("{\"Err\":")?; error.put(out)?; }
            }
            out.push("}")
        }
    }
    macro_rules! tuples {
        ($(($($n:tt $t:ident),+))*) => { $(impl<$($t: Put),+> Put for ($($t,)+) {
            fn put(&self, out: &mut Output) -> Option<()> {
                let mut first = true;
                out.push("[")?;
                $( if !first { out.push(",")?; } first = false; self.$n.put(out)?; )+
                let _ = first;
                out.push("]")
            }
        })* };
    }
    tuples!((0 A) (0 A,1 B) (0 A,1 B,2 C) (0 A,1 B,2 C,3 D));

    // A value that is about to move into the function, as it was before.
    pub(super) struct Raw(Option<String>);
    impl Raw {
        pub(super) fn of<T: Put + ?Sized>(value: &T) -> Raw { Raw(encode(value,false)) }
    }
    impl Put for Raw {
        fn put(&self, out: &mut Output) -> Option<()> { out.push(self.0.as_deref()?) }
    }
`;

export const decoder = String.raw`
    struct Reader<'a>(&'a str);
    impl Reader<'_> {
        fn eat(&mut self, token: &str) -> bool {
            self.0 = self.0.trim_start_matches([' ','\n','\r','\t']);
            if let Some(rest) = self.0.strip_prefix(token) { self.0 = rest; true } else { false }
        }
        fn expect(&mut self, token: &str) -> Option<()> {
            self.eat(token).then_some(())
        }
        fn number<T: ::std::str::FromStr>(&mut self) -> Option<T> {
            self.eat("");
            let n = self.0.find([',',']','}',' ','\n','\r','\t']).unwrap_or(self.0.len());
            let (token,rest) = self.0.split_at(n);
            self.0 = rest;
            let digits = token.strip_prefix('-').unwrap_or(token).as_bytes();
            if !digits.first()?.is_ascii_digit() ||
                (digits[0]==b'0' && digits.get(1).map(u8::is_ascii_digit).unwrap_or(false)) ||
                (token.contains('.') && !token.split_once('.')?.1.as_bytes().first()?.is_ascii_digit()) {
                return None
            }
            token.parse().ok()
        }
        fn next(&mut self) -> Option<char> {
            let ch = self.0.chars().next()?;
            self.0 = &self.0[ch.len_utf8()..];
            Some(ch)
        }
        fn hex(&mut self) -> Option<u32> {
            let mut n = 0;
            for _ in 0..4 { n = n*16 + self.next()?.to_digit(16)?; }
            Some(n)
        }
    }

    trait Get: Sized { fn get(r: &mut Reader<'_>) -> Option<Self>; }
    macro_rules! numbers {
        ($($ty:ty),*) => { $(impl Get for $ty {
            fn get(r: &mut Reader<'_>) -> Option<Self> { r.number() }
        })* };
    }
    numbers!(i8,i16,i32,i64,i128,isize,u8,u16,u32,u64,u128,usize,f32,f64);
    impl Get for bool {
        fn get(r: &mut Reader<'_>) -> Option<Self> {
            if r.eat("true") { Some(true) } else if r.eat("false") { Some(false) } else { None }
        }
    }
    impl Get for String {
        fn get(r: &mut Reader<'_>) -> Option<Self> {
            r.expect("\"")?;
            let mut s = String::new();
            loop {
                s.push(match r.next()? {
                    '"' => return Some(s),
                    '\0'..='\x1f' => return None,
                    '\\' => match r.next()? {
                        'b' => '\x08', 'f' => '\x0c', 'n' => '\n', 't' => '\t', 'r' => '\r',
                        c @ ('"'|'\\'|'/') => c,
                        'u' => {
                            let mut n = r.hex()?;
                            if (0xd800..=0xdbff).contains(&n) {
                                if r.next()? != '\\' || r.next()? != 'u' { return None }
                                let low = r.hex()?;
                                if !(0xdc00..=0xdfff).contains(&low) { return None }
                                n = 0x10000 + (n-0xd800)*1024 + (low-0xdc00);
                            }
                            char::from_u32(n)?
                        }
                        _ => return None,
                    },
                    c => c,
                });
            }
        }
    }
    impl<T: Get> Get for Vec<T> {
        fn get(r: &mut Reader<'_>) -> Option<Self> {
            r.expect("[")?;
            let mut v = Vec::new();
            if !r.eat("]") {
                loop {
                    if v.len()>=300000 { return None }
                    v.push(T::get(r)?);
                    if r.eat("]") { break }
                    r.expect(",")?;
                }
            }
            Some(v)
        }
    }
    impl<T: Get,const N:usize> Get for [T;N] {
        fn get(r: &mut Reader<'_>) -> Option<Self> {
            ::std::convert::TryFrom::try_from(Vec::<T>::get(r)?).ok()
        }
    }
    impl<T: Get> Get for Option<T> {
        fn get(r: &mut Reader<'_>) -> Option<Self> {
            if r.eat("null") { Some(None) } else { T::get(r).map(Some) }
        }
    }
    impl<T: Get,E: Get> Get for Result<T,E> {
        fn get(r: &mut Reader<'_>) -> Option<Self> {
            r.expect("{")?;
            let value = if r.eat("\"Ok\"") {
                r.expect(":")?;
                Ok(T::get(r)?)
            } else {
                r.expect("\"Err\"")?;
                r.expect(":")?;
                Err(E::get(r)?)
            };
            r.expect("}")?;
            Some(value)
        }
    }
    macro_rules! read_tuples {
        ($(($($t:ident),+))*) => { $(impl<$($t: Get),+> Get for ($($t,)+) {
            fn get(r: &mut Reader<'_>) -> Option<Self> {
                let mut first = true;
                r.expect("[")?;
                let value = ($({ if !first { r.expect(",")?; } first = false; <$t as Get>::get(r)? },)+);
                let _ = first;
                r.expect("]")?;
                Some(value)
            }
        })* };
    }
    read_tuples!((A) (A,B) (A,B,C) (A,B,C,D));
`;
