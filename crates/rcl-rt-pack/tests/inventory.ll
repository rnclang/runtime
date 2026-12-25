; A scenario that gets its hosts from --inventory. Its main calls
; rcl_run_inventory, so that this program holds the reader of the file and
; no other program does.
;
;   param inventory: Inventory
;   output: inventory

%field = type { ptr, i64 }
%record = type { ptr, i64, ptr, i64 }
%member = type { ptr, i64, ptr, i64, ptr, ptr }
%type = type { i64, ptr, ptr, ptr }
%param = type { ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, i64, i64, ptr, ptr, i64, i64, i64, ptr, i64 }
%program = type { ptr, i64, ptr, i64, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, ptr, i64 }

@inventory = private constant [9 x i8] c"inventory"
@display = private constant [9 x i8] c"Inventory"
@inventory.name = private constant [14 x i8] c"core/Inventory"
@host.name = private constant [9 x i8] c"core/Host"
@hosts = private constant [5 x i8] c"hosts"
@name = private constant [4 x i8] c"name"
@address = private constant [7 x i8] c"address"
@port = private constant [4 x i8] c"port"
@user = private constant [4 x i8] c"user"
@groups = private constant [6 x i8] c"groups"
@vars = private constant [4 x i8] c"vars"

@host.fields = private constant [6 x %field] [
  %field { ptr @name, i64 4 },
  %field { ptr @address, i64 7 },
  %field { ptr @port, i64 4 },
  %field { ptr @user, i64 4 },
  %field { ptr @groups, i64 6 },
  %field { ptr @vars, i64 4 }
]
@host = private constant %record { ptr @host.name, i64 9, ptr @host.fields, i64 6 }
@inventory.fields = private constant [1 x %field] [%field { ptr @hosts, i64 5 }]
@inventory.record = private constant %record { ptr @inventory.name, i64 14, ptr @inventory.fields, i64 1 }

@type.any = private constant %type { i64 0, ptr null, ptr null, ptr null }
@type.int = private constant %type { i64 3, ptr null, ptr null, ptr null }
@type.string = private constant %type { i64 7, ptr null, ptr null, ptr null }
@type.groups = private constant %type { i64 9, ptr @type.string, ptr null, ptr null }
@type.vars = private constant %type { i64 10, ptr @type.any, ptr null, ptr null }
@host.members = private constant [6 x %member] [
  %member { ptr @type.string, i64 0, ptr null, i64 0, ptr null, ptr null },
  %member { ptr @type.string, i64 1, ptr null, i64 0, ptr null, ptr null },
  %member { ptr @type.int, i64 0, ptr null, i64 0, ptr null, ptr null },
  %member { ptr @type.string, i64 1, ptr null, i64 0, ptr null, ptr null },
  %member { ptr @type.groups, i64 0, ptr null, i64 0, ptr null, ptr null },
  %member { ptr @type.vars, i64 0, ptr null, i64 0, ptr null, ptr null }
]
@type.host = private constant %type { i64 11, ptr null, ptr @host, ptr @host.members }
@type.hosts = private constant %type { i64 9, ptr @type.host, ptr null, ptr null }
@inventory.members = private constant [1 x %member] [%member { ptr @type.hosts, i64 0, ptr null, i64 0, ptr null, ptr null }]
@type.inventory = private constant %type { i64 11, ptr null, ptr @inventory.record, ptr @inventory.members }

@param = private constant %param {
  ptr @inventory, i64 9, ptr @inventory, i64 9, ptr @type.inventory, ptr @display, i64 9,
  ptr null, i64 0, ptr null, i64 0, i64 0, i64 0, ptr null, ptr null, i64 0, i64 0, i64 0, ptr null, i64 0
}
@program = private constant %program {
  ptr null, i64 0, ptr @param, i64 1, i64 1, ptr null, i64 0, ptr @output, ptr null, i64 0,
  ptr null, i64 0, ptr null, i64 0, ptr null, i64 0,
  ptr null, ptr null, i64 0, ptr null, i64 0, ptr null,
  ptr null, i64 0
}

define i32 @main(i32 %argc, ptr %argv) {
entry:
  call void @rcl_abi_1()
  %status = call i32 @rcl_run_inventory(i32 %argc, ptr %argv, ptr @program)
  ret i32 %status
}

define internal i32 @output(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %inventory = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 0)
  call void @rcl_v_copy(ptr %inventory, ptr %out)
  ret i32 0
}

; The same scenario as a library, which names rcl_library_hosts for the same
; reason. library.c loads it beside the library of library.ll.

%text = type { ptr, i64 }
%library = type { i32, ptr, ptr, ptr, ptr, ptr, ptr }

@description = internal global ptr null
@library = private constant %library {
  i32 0, ptr @describe, ptr @create, ptr @rcl_library_perform, ptr @rcl_library_cancel, ptr @result, ptr @rcl_library_destroy
}

define ptr @fleet_library() {
entry:
  call void @rcl_abi_1()
  ret ptr @library
}

define internal %text @describe() {
entry:
  %out = alloca %text
  call void @rcl_library_describe(ptr @program, ptr @rcl_library_hosts, ptr @description, ptr %out)
  %text = load %text, ptr %out
  ret %text %text
}

define internal ptr @create(ptr %request) {
entry:
  %run = call ptr @rcl_library_create(ptr @program, ptr @rcl_library_hosts, ptr %request)
  ret ptr %run
}

define internal %text @result(ptr %run) {
entry:
  %out = alloca %text
  call void @rcl_library_result(ptr %run, ptr %out)
  %text = load %text, ptr %out
  ret %text %text
}
