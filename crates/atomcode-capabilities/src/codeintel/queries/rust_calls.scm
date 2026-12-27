(call_expression
  function: (identifier) @callee)
(call_expression
  function: (scoped_identifier
    !path
    name: (identifier) @callee))
(call_expression
  function: (scoped_identifier
    path: (_) @path
    name: (identifier) @callee))
(call_expression
  function: (field_expression
    value: (_) @on
    field: (field_identifier) @callee))
; With the type written out: `parse::<u8>()`.
(call_expression
  function: (generic_function
    function: (identifier) @callee))
(call_expression
  function: (generic_function
    function: (scoped_identifier
      path: (_) @path
      name: (identifier) @callee)))
(call_expression
  function: (generic_function
    function: (field_expression
      value: (_) @on
      field: (field_identifier) @callee)))
