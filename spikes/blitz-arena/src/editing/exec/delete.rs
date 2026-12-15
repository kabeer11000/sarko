//! Deleting the selection and the commands that insert or delete content (delete,
//! forwardDelete, insertText, insertParagraph, insertLineBreak, insertHTML, insertImage,
//! insertHorizontalRule). https://w3c.github.io/editing/docs/execCommand/#deleting-the-selection

use crate::engine::Root;

/// Actions of the commands in this file; None when `cmd` is not one here.
pub fn action(_r: &mut Root, _cmd: &'static str, _value: &str) -> Option<bool> {
    None
}
