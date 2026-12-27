; JavaScript/JSX/TSX: functions, classes, methods, arrow functions

(function_declaration
  name: (identifier) @name) @definition

(class_declaration
  name: (identifier) @name) @definition

(method_definition
  name: (property_identifier) @name) @definition

(lexical_declaration
  (variable_declarator
    name: (identifier) @name
    value: [(arrow_function) (function_expression)])) @definition

(variable_declaration
  (variable_declarator
    name: (identifier) @name
    value: [(arrow_function) (function_expression)])) @definition

; A component or hook wrapped where it is defined: `const Row = memo(() => ...)`.
(program
  (lexical_declaration
    (variable_declarator
      name: (identifier) @name
      value: (call_expression
        arguments: (arguments . [(arrow_function) (function_expression)])))) @definition)

(program
  (export_statement
    declaration: (lexical_declaration
      (variable_declarator
        name: (identifier) @name
        value: (call_expression
          arguments: (arguments . [(arrow_function) (function_expression)])))) @definition))

(generator_function_declaration
  name: (identifier) @name) @definition

(field_definition
  property: (property_identifier) @name
  value: [(arrow_function) (function_expression)]) @definition
