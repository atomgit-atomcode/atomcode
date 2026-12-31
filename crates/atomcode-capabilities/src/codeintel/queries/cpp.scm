; C++: functions, classes, structs, methods, namespaces, templates

; `field_identifier`: a method written inside its class.
(function_definition
  declarator: (function_declarator
    declarator: [
      (identifier)
      (field_identifier)
      (qualified_identifier)
      (destructor_name)
      (operator_name)
    ] @name)) @definition

(function_definition
  declarator: (reference_declarator
    (function_declarator
      declarator: [
      (identifier)
      (field_identifier)
      (qualified_identifier)
      (destructor_name)
      (operator_name)
    ] @name))) @definition

; One that returns a pointer has its name one or two levels deeper.
(function_definition
  declarator: (pointer_declarator
    declarator: (function_declarator
    declarator: [
      (identifier)
      (field_identifier)
      (qualified_identifier)
      (destructor_name)
      (operator_name)
    ] @name))) @definition

(function_definition
  declarator: (pointer_declarator
    declarator: (pointer_declarator
      declarator: (function_declarator
    declarator: [
      (identifier)
      (field_identifier)
      (qualified_identifier)
      (destructor_name)
      (operator_name)
    ] @name)))) @definition

(class_specifier
  name: (type_identifier) @name) @definition

(struct_specifier
  name: (type_identifier) @name) @definition

(namespace_definition
  name: (namespace_identifier) @name) @definition

(enum_specifier
  name: (type_identifier) @name) @definition
