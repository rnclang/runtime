; A module written by hand that makes a scenario a library (docs/abi.md,
; "Functions of the module"). `cargo xtask abi-test` links it as a program,
; whose `main` calls the library as a host does, and on macOS as a shared
; library that library.c loads. The scenario:
;
;   param pause: string
;   secret token: string
;
;   exec ["/bin/sh", "-c", "test $1 = 0 || exec sleep $1", "sh", pause]:
;     stdin: token
;   output: pause
;
; The process does not read its input.

%text = type { ptr, i64 }
%secret = type { %text, %text }
%request = type { %text, ptr, i64, ptr, i64, ptr, ptr }
%library = type { i32, ptr, ptr, ptr, ptr, ptr, ptr }

%pos = type { ptr, i64, i64, i64 }
%arg = type { ptr, i64, i64, ptr, i64, ptr, i64 }
%step = type { i64, ptr, i64, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, i64 }
%type = type { i64, ptr, ptr, ptr }
%param = type { ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, i64, i64, ptr, ptr, i64, i64, i64, ptr, i64 }
%program = type { ptr, i64, ptr, i64, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, i64, ptr, i64, ptr, ptr, i64, ptr, i64, ptr, ptr, i64 }

@s.file = private unnamed_addr constant [8 x i8] c"site.rcl"
@s.cmd = private unnamed_addr constant [3 x i8] c"cmd"
@s.stdin = private unnamed_addr constant [5 x i8] c"stdin"
@s.pause = private unnamed_addr constant [5 x i8] c"pause"
@s.token = private unnamed_addr constant [5 x i8] c"token"
@s.string = private unnamed_addr constant [6 x i8] c"string"
@s.shell = private unnamed_addr constant [7 x i8] c"/bin/sh"
@s.c = private unnamed_addr constant [2 x i8] c"-c"
@s.script = private unnamed_addr constant [28 x i8] c"test $1 = 0 || exec sleep $1"
@s.sh = private unnamed_addr constant [2 x i8] c"sh"

@positions = private constant [1 x %pos] [%pos { ptr @s.file, i64 8, i64 4, i64 1 }]
@type.string = private constant %type { i64 7, ptr null, ptr null, ptr null }
@params = private constant [2 x %param] [
  %param {
    ptr @s.pause, i64 5, ptr @s.pause, i64 5, ptr @type.string, ptr @s.string, i64 6,
    ptr null, i64 0, ptr null, i64 0, i64 0, i64 0, ptr null, ptr null, i64 0, i64 0, i64 0, ptr null, i64 0
  },
  %param {
    ptr @s.token, i64 5, ptr @s.token, i64 5, ptr @type.string, ptr @s.string, i64 6,
    ptr null, i64 0, ptr null, i64 0, i64 0, i64 1, ptr null, ptr null, i64 0, i64 1, i64 0, ptr null, i64 0
  }
]
@args = private constant [2 x %arg] [
  %arg { ptr @s.cmd, i64 3, i64 0, ptr @arg.cmd, i64 0, ptr null, i64 0 },
  %arg { ptr @s.stdin, i64 5, i64 0, ptr @arg.stdin, i64 2, ptr null, i64 0 }
]
@steps = private constant [1 x %step] [
  %step { i64 1, ptr @rcl_op_exec, i64 0, i64 2, ptr @args, i64 2, ptr null, i64 0, ptr null, ptr null, i64 0, ptr null, i64 0, i64 1 }
]
@program = private constant %program {
  ptr @positions, i64 1, ptr @params, i64 2, i64 3, ptr @steps, i64 1, ptr @output, ptr null, i64 0,
  ptr null, i64 0, ptr @s.file, i64 8, ptr null, i64 0,
  ptr null, ptr null, i64 0, ptr null, i64 0, ptr null,
  ptr null, i64 0
}

; The part of a module for a library.

@description = internal global ptr null
@library = private constant %library {
  i32 0, ptr @describe, ptr @create, ptr @rcl_library_perform, ptr @rcl_library_cancel, ptr @result, ptr @rcl_library_destroy
}

define ptr @site_library() {
entry:
  call void @rcl_abi_1()
  ret ptr @library
}

define internal %text @describe() {
entry:
  %out = alloca %text
  call void @rcl_library_describe(ptr @program, ptr null, ptr @description, ptr %out)
  %text = load %text, ptr %out
  ret %text %text
}

define internal ptr @create(ptr %request) {
entry:
  %run = call ptr @rcl_library_create(ptr @program, ptr null, ptr %request)
  ret ptr %run
}

define internal %text @result(ptr %run) {
entry:
  %out = alloca %text
  call void @rcl_library_result(ptr %run, ptr %out)
  %text = load %text, ptr %out
  ret %text %text
}

define internal i32 @arg.cmd(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %items = alloca [5 x { i64, i64 }]
  call void @llvm.memset.p0.i64(ptr %items, i8 0, i64 80, i1 false)
  %c = getelementptr [5 x { i64, i64 }], ptr %items, i64 0, i64 1
  %script = getelementptr [5 x { i64, i64 }], ptr %items, i64 0, i64 2
  %sh = getelementptr [5 x { i64, i64 }], ptr %items, i64 0, i64 3
  %last = getelementptr [5 x { i64, i64 }], ptr %items, i64 0, i64 4
  call void @rcl_v_str(ptr @s.shell, i64 7, ptr %items)
  call void @rcl_v_str(ptr @s.c, i64 2, ptr %c)
  call void @rcl_v_str(ptr @s.script, i64 28, ptr %script)
  call void @rcl_v_str(ptr @s.sh, i64 2, ptr %sh)
  %pause = call ptr @rcl_frame_get(ptr %frame, i64 1, i64 0)
  call void @rcl_v_copy(ptr %pause, ptr %last)
  call void @rcl_list_new(ptr %items, i64 5, ptr %out)
  call void @rcl_v_drop(ptr %last)
  ret i32 0
}

define internal i32 @arg.stdin(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %token = call ptr @rcl_frame_get(ptr %frame, i64 1, i64 1)
  call void @rcl_v_copy(ptr %token, ptr %out)
  ret i32 0
}

define internal i32 @output(ptr %ctx, ptr %frame, ptr %out) {
entry:
  %pause = call ptr @rcl_frame_get(ptr %frame, i64 0, i64 0)
  call void @rcl_v_copy(ptr %pause, ptr %out)
  ret i32 0
}

declare void @llvm.memset.p0.i64(ptr, i8, i64, i1)

; A host: it writes the events to standard error, and the description and the
; result to standard output, each with a line end. A shared library does not
; keep it.

@h.arguments = private unnamed_addr constant [14 x i8] c"{\22pause\22: \220\22}"
@h.value = private unnamed_addr constant [6 x i8] c"s3cr3t"
@h.end = private unnamed_addr constant [1 x i8] c"\0A"
@h.secret = private constant %secret { %text { ptr @s.token, i64 5 }, %text { ptr @h.value, i64 6 } }
@h.request = private constant %request {
  %text { ptr @h.arguments, i64 14 }, ptr @h.secret, i64 1, ptr null, i64 0, ptr @event, ptr inttoptr (i64 2 to ptr)
}

declare i64 @write(i32, ptr, i64)

define internal void @line(i32 %fd, %text %text) {
entry:
  %bytes = extractvalue %text %text, 0
  %length = extractvalue %text %text, 1
  %a = call i64 @write(i32 %fd, ptr %bytes, i64 %length)
  %b = call i64 @write(i32 %fd, ptr @h.end, i64 1)
  ret void
}

; The context is the number of the descriptor.
define internal void @event(ptr %context, %text %event) {
entry:
  %fd = ptrtoint ptr %context to i32
  call void @line(i32 %fd, %text %event)
  ret void
}

define i32 @main(i32 %argc, ptr %argv) {
entry:
  %library = call ptr @site_library()
  %f.describe = getelementptr %library, ptr %library, i32 0, i32 1
  %f.create = getelementptr %library, ptr %library, i32 0, i32 2
  %f.perform = getelementptr %library, ptr %library, i32 0, i32 3
  %f.result = getelementptr %library, ptr %library, i32 0, i32 5
  %f.destroy = getelementptr %library, ptr %library, i32 0, i32 6
  %describe = load ptr, ptr %f.describe
  %create = load ptr, ptr %f.create
  %perform = load ptr, ptr %f.perform
  %result = load ptr, ptr %f.result
  %destroy = load ptr, ptr %f.destroy
  %description = call %text %describe()
  call void @line(i32 1, %text %description)
  %run = call ptr %create(ptr @h.request)
  %status = call i32 %perform(ptr %run)
  %text = call %text %result(ptr %run)
  call void @line(i32 1, %text %text)
  call void %destroy(ptr %run)
  ret i32 %status
}
