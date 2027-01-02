use super::*;

/// Reads the array as execve does.
#[expect(unsafe_code, reason = "only the kernel reads this array in production")]
fn read(strings: &Strings) -> Vec<CString> {
    let array = strings.as_ptr();
    let mut found = Vec::new();
    loop {
        // SAFETY: the array ends in a null pointer, and the loop stops there.
        let string = unsafe { *array.add(found.len()) };
        if string.is_null() {
            return found;
        }
        // SAFETY: `strings` owns every string the array points to, and each is terminated.
        found.push(unsafe { CStr::from_ptr(string) }.to_owned());
    }
}

#[test]
fn arrays_stay_valid_when_they_move_to_another_thread() {
    for values in [vec![], vec![c""], vec![c"env", c"-i", c"NAME=value"]] {
        let values: Vec<CString> = values.into_iter().map(CStr::to_owned).collect();
        let strings = Box::new(Strings::new(values.clone()));
        let found = std::thread::spawn(move || read(&strings)).join().unwrap();
        assert_eq!(found, values);
    }
}
