(call_expression
  function: (identifier) @callee)
(call_expression
  function: (field_expression
    argument: (_) @on
    field: (field_identifier) @callee))
(call_expression
  function: (field_expression
    argument: (_) @on
    field: (template_method
      name: (field_identifier) @callee)))
(call_expression
  function: (template_function
    name: (identifier) @callee))
(call_expression
  function: (qualified_identifier
    !scope
    name: (identifier) @callee))
(call_expression
  function: (qualified_identifier
    scope: (_) @path
    name: (identifier) @callee))
(call_expression
  function: (qualified_identifier
    name: (qualified_identifier
      scope: (_) @path
      name: (identifier) @callee)))
(call_expression
  function: (qualified_identifier
    scope: (_) @path
    name: (template_function
      name: (identifier) @callee)))
(new_expression
  type: (type_identifier) @callee)
