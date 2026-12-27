; C: functions, structs, enums, typedefs

(function_definition
  declarator: (function_declarator
    declarator: (identifier) @name)) @definition

; One that returns a pointer has its name one or two levels deeper.
(function_definition
  declarator: (pointer_declarator
    declarator: (function_declarator
    declarator: (identifier) @name))) @definition

(function_definition
  declarator: (pointer_declarator
    declarator: (pointer_declarator
      declarator: (function_declarator
    declarator: (identifier) @name)))) @definition

(struct_specifier
  name: (type_identifier) @name) @definition

(enum_specifier
  name: (type_identifier) @name) @definition

(type_definition
  declarator: (type_identifier) @name) @definition
