; The entry points of inventory-program.ll as a command and a library.

define i32 @main(i32 %argc, ptr %argv) {
entry:
  call void @rcl_abi_1()
  %status = call i32 @rcl_run_inventory(i32 %argc, ptr %argv, ptr @program)
  ret i32 %status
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
