; Markup hidden by `editor.markdown-preview`, styled after glow's rendering.

; Headings: hide the marker and the space after it; the heading text keeps its highlight.
((atx_h1_marker) @conceal (#set! conceal.trailing-whitespace))
((atx_h2_marker) @conceal (#set! conceal.trailing-whitespace))
((atx_h3_marker) @conceal (#set! conceal.trailing-whitespace))
((atx_h4_marker) @conceal (#set! conceal.trailing-whitespace))
((atx_h5_marker) @conceal (#set! conceal.trailing-whitespace))
((atx_h6_marker) @conceal (#set! conceal.trailing-whitespace))

; Bullets. The marker tokens include the whitespace after them, which stays visible.
; A soft-wrapped list item continues below its text (`@conceal.indent`).
((list_marker_minus) @conceal @conceal.indent (#set! conceal "•") (#set! conceal.trim-whitespace))
((list_marker_plus) @conceal @conceal.indent (#set! conceal "•") (#set! conceal.trim-whitespace))
((list_marker_star) @conceal @conceal.indent (#set! conceal "•") (#set! conceal.trim-whitespace))
[
  (list_marker_dot)
  (list_marker_parenthesis)
] @conceal.indent

; Task lists.
((task_list_marker_checked) @conceal @conceal.indent (#set! conceal "[✓]"))
(task_list_marker_unchecked) @conceal.indent

; Block quotes. The bar is drawn again on every soft-wrapped row.
((block_quote_marker) @conceal @conceal.indent
  (#set! conceal "│")
  (#set! conceal.trim-whitespace)
  (#set! conceal.repeat))
((block_continuation) @conceal @conceal.indent
  (#match? @conceal "^>")
  (#set! conceal "│")
  (#set! conceal.trim-whitespace)
  (#set! conceal.repeat))

; Fenced code blocks: the fences and the language tag.
(fenced_code_block_delimiter) @conceal
(info_string) @conceal

; Tables: the columns are lined up and the pipes drawn as box lines by the editor. A table
; wider than the view has its cells wrapped inside their columns; rows are never soft-wrapped.
(pipe_table) @conceal.table
