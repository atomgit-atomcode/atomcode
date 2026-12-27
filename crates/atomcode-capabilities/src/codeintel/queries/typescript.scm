; TypeScript: functions, classes, interfaces, type aliases, enums

(function_declaration
  name: (identifier) @name) @definition

(class_declaration
  name: (type_identifier) @name) @definition

(interface_declaration
  name: (type_identifier) @name) @definition

(type_alias_declaration
  name: (type_identifier) @name) @definition

(enum_declaration
  name: (identifier) @name) @definition

(method_definition
  name: (property_identifier) @name) @definition

(lexical_declaration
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

(abstract_class_declaration
  name: (type_identifier) @name) @definition

(variable_declaration
  (variable_declarator
    name: (identifier) @name
    value: [(arrow_function) (function_expression)])) @definition

(public_field_definition
  name: (property_identifier) @name
  value: [(arrow_function) (function_expression)]) @definition
