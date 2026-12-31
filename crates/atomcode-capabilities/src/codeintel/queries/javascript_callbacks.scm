; Functions without a name of their own, and what says which one it is: the call they are
; handed to, or what they are assigned to.
(call_expression
  arguments: (arguments [(arrow_function) (function_expression)] @function)) @call
(new_expression
  arguments: (arguments [(arrow_function) (function_expression)] @function)) @call
(assignment_expression
  left: (_) @name
  right: [(arrow_function) (function_expression)] @function)
(pair
  key: (_) @name
  value: [(arrow_function) (function_expression)] @function)
(export_statement
  value: [(arrow_function) (function_expression)] @function)
