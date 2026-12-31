(call_expression
  function: (identifier) @callee)
(call_expression
  function: (member_expression
    object: (_) @on
    property: (property_identifier) @callee))
(new_expression
  constructor: (identifier) @callee)
